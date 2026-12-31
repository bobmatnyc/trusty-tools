//! Dedup coverage for stale duplicate session records (#2306).
//!
//! Why: `session_manager/tests.rs` is at the 1500-SLOC test cap; this
//! #2306-specific coverage lives here so neither file grows past its limit,
//! mirroring the pattern established by `backfill_tests.rs` /
//! `decommission_worktree_tests.rs`. It reuses the sibling `tests` module's
//! `FakeTmuxDriver` scaffolding for the reconcile integration tests, and drives
//! the pure planner [`super::dedup::plan_dedup`] / predicate
//! [`super::dedup::is_resolved_existing`] directly for the algorithm cases (no
//! real tmux — the #1790 guard). Existence checks use real [`TempDir`]s so
//! `is_resolved_existing`'s `Path::exists()` call observes genuine filesystem
//! state rather than being mocked.
//! What: unit tests for the grouping/eligibility/live-group rules of
//! `plan_dedup` post the #2306 review fix — a resolved, still-existing
//! `workspace_path` can NEVER be a dedup loser, regardless of group size or
//! recency, because `source_id` groups by repository and multiple concurrent
//! worktree sessions of one repo legitimately share a group — plus end-to-end
//! `reconcile_on_boot` tests proving the same invariant holds through the full
//! boot path.
//! Test: this file IS the test module; run with `cargo test -p trusty-mpm`.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Mutex;

use chrono::{Duration, Utc};
use tempfile::TempDir;

use super::dedup::{is_resolved_existing, plan_dedup, plan_workspace_duplicates};
use super::manager::{ManagedError, ManagedTmuxDriver};
use super::record::{ManagedSessionId, ManagedSessionState, SessionRecord};
use super::tests::FakeTmuxDriver;
use crate::session_manager::SessionManager;

/// Build a `SessionRecord` with only the fields the dedup logic reads varying.
///
/// Why: `plan_dedup` keys off `source_id`, `workspace_path`, `state`,
/// `tmux_name`, `last_activity_at`, and `created_at`; a compact builder keeps
/// the 20-field struct literal out of every test. `ws_path = None` models the
/// `/unknown` stub (no `workspace_path`); pass a real, existing directory to
/// model a resolved-existing record, or a path that was never created (or was
/// removed) to model a resolved-but-dead one.
/// Test: used by every test in this module.
#[allow(clippy::too_many_arguments)]
fn rec(
    tmux_name: &str,
    source_id: Option<&str>,
    ws_path: Option<&PathBuf>,
    state: ManagedSessionState,
    activity_offset_secs: i64,
) -> SessionRecord {
    let created = Utc::now();
    SessionRecord {
        context_usage: None,
        parent_session_id: None,
        tmux_session_id: None,
        id: ManagedSessionId::new(),
        tmux_name: tmux_name.into(),
        cwd: ws_path
            .cloned()
            .unwrap_or_else(|| PathBuf::from("/unknown")),
        task: "t".into(),
        state,
        created_at: created,
        last_activity_at: Some(created + Duration::seconds(activity_offset_secs)),
        workspace_path: ws_path.cloned(),
        repo_url: None,
        branch: None,
        pending_decision: None,
        proposed_default: None,
        pending_decision_id: None,
        last_answer: None,
        blocked_prompt: None,
        correlation: Default::default(),
        runtime: Default::default(),
        ephemeral: false,
        workspace_owned: false,
        source_id: source_id.map(Into::into),
        conversation: Default::default(),
        claude_session_id: None,
        scrollback_path: None,
        last_cwd: None,
        deliverable_id: None,
        pane_id: None,
        tmux_server: None,
        tmux_socket: None,
        injection_status: Default::default(),
        worktree_owner: None,
        terminal_at: None,
        stop_cause: None,
        kind: Default::default(),
        claude_sandbox: false,
        sandbox_not_enforcing: None,
    }
}

// ---------------------------------------------------------------------
// `is_resolved_existing` predicate — the #2306 review-fixed safety boundary.
// ---------------------------------------------------------------------

/// A record whose `workspace_path` points at a real, currently-existing
/// directory is resolved-existing.
///
/// Why: this is the exact predicate both `plan_dedup`'s partition and the
/// belt-and-suspenders recheck at the decommission call site rely on; it must
/// observe genuine disk state, hence a real `TempDir`.
/// Test: this function IS the test.
#[test]
fn is_resolved_existing_true_for_real_dir() {
    let dir = TempDir::new().unwrap();
    let r = rec(
        "tm-proj-01",
        Some("proj"),
        Some(&dir.path().to_path_buf()),
        ManagedSessionState::Stopped,
        0,
    );
    assert!(is_resolved_existing(&r));
}

/// A record whose `workspace_path` is set but the directory does not (or no
/// longer) exists on disk is NOT resolved-existing.
///
/// Why: this is the "resolved-but-dead" case — e.g. a worktree removed by
/// other means — which must be dedup-loser-eligible since there is nothing
/// left on disk to lose.
/// Test: this function IS the test.
#[test]
fn is_resolved_existing_false_for_missing_dir() {
    let dir = TempDir::new().unwrap();
    let ghost = dir.path().join("never-existed");
    let r = rec(
        "tm-proj-01",
        Some("proj"),
        Some(&ghost),
        ManagedSessionState::Stopped,
        0,
    );
    assert!(!is_resolved_existing(&r));
}

/// Neither a bare `None` `workspace_path` nor the literal `/unknown` sentinel
/// path counts as resolved-existing.
///
/// Why: both represent "never resolved" records; guards against a stray
/// literal `/unknown` `PathBuf` ever slipping past the check.
/// Test: this function IS the test.
#[test]
fn is_resolved_existing_false_for_none_and_unknown_sentinel() {
    let none_ws = rec(
        "tm-proj-01",
        Some("proj"),
        None,
        ManagedSessionState::Stopped,
        0,
    );
    assert!(!is_resolved_existing(&none_ws));

    let sentinel = PathBuf::from("/unknown");
    let literal_unknown = rec(
        "tm-proj-02",
        Some("proj"),
        Some(&sentinel),
        ManagedSessionState::Stopped,
        0,
    );
    assert!(!is_resolved_existing(&literal_unknown));
}

// ---------------------------------------------------------------------
// `plan_dedup` — grouping / eligibility / live-group rules.
// ---------------------------------------------------------------------

/// (i, REWRITE of the pre-review `plan_dedup_three_way_group_one_survivor`):
/// two DISTINCT resolved-and-existing workspace paths sharing one
/// `source_id`, both `Stopped`, no live tmux → NEITHER is a loser.
///
/// Why: this is the exact scenario the review flagged as a data-loss bug —
/// `source_id` is per-repository, so two concurrent worktree sessions of one
/// repo share a group. The old policy collapsed this to "keep the newest,"
/// which would `git worktree remove --force` real work. The fixed rule must
/// leave both untouched regardless of recency.
/// Test: this function IS the test.
#[test]
fn plan_dedup_two_resolved_existing_paths_untouched() {
    let dir_a = TempDir::new().unwrap();
    let dir_b = TempDir::new().unwrap();
    let older = rec(
        "tm-proj-01",
        Some("proj"),
        Some(&dir_a.path().to_path_buf()),
        ManagedSessionState::Stopped,
        1,
    );
    let newer = rec(
        "tm-proj-02",
        Some("proj"),
        Some(&dir_b.path().to_path_buf()),
        ManagedSessionState::Stopped,
        99, // more recent — must NOT matter; both are resolved-existing
    );

    let losers = plan_dedup(&[older, newer], &HashSet::new());
    assert!(
        losers.is_empty(),
        "two resolved-existing distinct-path records must both survive: {losers:?}"
    );
}

/// A canonical resolved-existing record + a stale `/unknown` adopted record
/// sharing one `source_id`, both `Stopped`, no live tmux → the `/unknown`
/// record is the loser; the canonical one survives.
///
/// Why: this IS the #2306 target scenario — the core property the whole
/// feature exists to fix.
/// Test: this function IS the test.
#[test]
fn plan_dedup_prefers_resolved_existing_over_unknown() {
    let dir = TempDir::new().unwrap();
    let resolved = rec(
        "tm-proj-01",
        Some("proj"),
        Some(&dir.path().to_path_buf()),
        ManagedSessionState::Stopped,
        10,
    );
    let unknown = rec(
        "tm-proj-02",
        Some("proj"),
        None,
        ManagedSessionState::Stopped,
        99, // more recent, but must NOT win — resolved-existing beats /unknown
    );
    let resolved_id = resolved.id;
    let unknown_id = unknown.id;

    let losers = plan_dedup(&[resolved, unknown], &HashSet::new());
    assert_eq!(
        losers,
        vec![unknown_id],
        "the /unknown stub must be the loser"
    );
    assert!(
        !losers.contains(&resolved_id),
        "the resolved-existing record must survive"
    );
}

/// A resolved-but-path-deleted record + a resolved-existing record sharing one
/// `source_id`, both `Stopped`, no live tmux → the dead-path record is the
/// loser, regardless of recency.
///
/// Why: "resolved" alone (a non-`None` `workspace_path`) is not enough to
/// protect a record — only a path that still `exists()` does. This proves the
/// dead-path case is still caught even though it superficially "looks like" a
/// concurrent-session record (non-`None` `workspace_path`).
/// Test: this function IS the test.
#[test]
fn plan_dedup_dead_path_loses_to_resolved_existing() {
    let dir = TempDir::new().unwrap();
    let ghost_dir = TempDir::new().unwrap();
    let ghost_path = ghost_dir.path().join("removed-worktree");
    // ghost_path is never created — models a resolved path whose directory
    // was already removed by other means.

    let existing = rec(
        "tm-proj-01",
        Some("proj"),
        Some(&dir.path().to_path_buf()),
        ManagedSessionState::Stopped,
        1,
    );
    let dead = rec(
        "tm-proj-02",
        Some("proj"),
        Some(&ghost_path),
        ManagedSessionState::Stopped,
        99, // more recent, but must NOT matter — the path is dead
    );
    let existing_id = existing.id;
    let dead_id = dead.id;

    let losers = plan_dedup(&[existing, dead], &HashSet::new());
    assert_eq!(
        losers,
        vec![dead_id],
        "the dead-path record must be the loser"
    );
    assert!(!losers.contains(&existing_id));
}

/// A three-way mixed group (resolved-existing + resolved-dead + /unknown)
/// sharing one `source_id`: the resolved-existing member survives, BOTH
/// others are losers.
///
/// Why: generalises the categorical-exclusion rule beyond two-member groups —
/// every non-resolved-existing member is superseded once any
/// resolved-existing member is present, independent of group size.
/// Test: this function IS the test.
#[test]
fn plan_dedup_mixed_three_way_group_existing_survives_others_lose() {
    let dir = TempDir::new().unwrap();
    let ghost_dir = TempDir::new().unwrap();
    let ghost_path = ghost_dir.path().join("removed-worktree");

    let existing = rec(
        "tm-proj-01",
        Some("proj"),
        Some(&dir.path().to_path_buf()),
        ManagedSessionState::Stopped,
        1,
    );
    let dead = rec(
        "tm-proj-02",
        Some("proj"),
        Some(&ghost_path),
        ManagedSessionState::Stopped,
        50,
    );
    let unknown = rec(
        "tm-proj-03",
        Some("proj"),
        None,
        ManagedSessionState::Stopped,
        99,
    );
    let existing_id = existing.id;
    let dead_id = dead.id;
    let unknown_id = unknown.id;

    let losers = plan_dedup(&[existing, dead, unknown], &HashSet::new());
    let got: HashSet<ManagedSessionId> = losers.iter().copied().collect();
    let expected: HashSet<ManagedSessionId> = [dead_id, unknown_id].into_iter().collect();
    assert_eq!(got, expected);
    assert!(!losers.contains(&existing_id));
}

/// A group with ANY live-tmux member is left entirely untouched.
///
/// Why: the live pane is authoritative; dedup must only quiesce fully-stopped
/// groups (issue nuance) — verified independent of the eligibility rule above.
/// Test: this function IS the test.
#[test]
fn plan_dedup_live_group_untouched() {
    let dir = TempDir::new().unwrap();
    let live = rec(
        "tm-proj-01",
        Some("proj"),
        Some(&dir.path().to_path_buf()),
        ManagedSessionState::Active,
        10,
    );
    let stale = rec(
        "tm-proj-02",
        Some("proj"),
        None,
        ManagedSessionState::Stopped,
        5,
    );
    let mut live_names = HashSet::new();
    live_names.insert("tm-proj-01".to_string());

    let losers = plan_dedup(&[live, stale], &live_names);
    assert!(
        losers.is_empty(),
        "a group with a live member must be untouched: {losers:?}"
    );
}

/// Records with distinct `source_id`s are distinct projects — never merged.
///
/// Why: dedup must not collapse two legitimately-separate projects.
/// Test: this function IS the test.
#[test]
fn plan_dedup_distinct_source_ids_untouched() {
    let dir = TempDir::new().unwrap();
    let a = rec(
        "tm-a-01",
        Some("proj-a"),
        Some(&dir.path().to_path_buf()),
        ManagedSessionState::Stopped,
        10,
    );
    let b = rec(
        "tm-b-01",
        Some("proj-b"),
        None,
        ManagedSessionState::Stopped,
        10,
    );
    let losers = plan_dedup(&[a, b], &HashSet::new());
    assert!(
        losers.is_empty(),
        "distinct projects must be untouched: {losers:?}"
    );
}

/// A `/unknown`-only group (zero resolved-existing members): the most-recent
/// record survives, the rest are losers.
///
/// Why: when nothing in the group is resolved-existing, there is nothing on
/// disk to lose — the tie-break falls through to recency.
/// Test: this function IS the test.
#[test]
fn plan_dedup_unknown_only_group_keeps_most_recent() {
    let older = rec(
        "tm-proj-01",
        Some("proj"),
        None,
        ManagedSessionState::Stopped,
        5,
    );
    let newer = rec(
        "tm-proj-02",
        Some("proj"),
        None,
        ManagedSessionState::Stopped,
        50,
    );
    let older_id = older.id;
    let newer_id = newer.id;

    let losers = plan_dedup(&[older, newer], &HashSet::new());
    assert_eq!(
        losers,
        vec![older_id],
        "with no resolved-existing record, the older /unknown loses"
    );
    assert!(!losers.contains(&newer_id));
}

/// A single record per project is never a duplicate.
///
/// Why: guard against decommissioning a lone record.
/// Test: this function IS the test.
#[test]
fn plan_dedup_singleton_group_untouched() {
    let dir = TempDir::new().unwrap();
    let only = rec(
        "tm-proj-01",
        Some("proj"),
        Some(&dir.path().to_path_buf()),
        ManagedSessionState::Stopped,
        10,
    );
    assert!(plan_dedup(&[only], &HashSet::new()).is_empty());
}

// ---------------------------------------------------------------------
// `reconcile_on_boot` — end-to-end wiring.
// ---------------------------------------------------------------------

/// End-to-end: `reconcile_on_boot` collapses a quiesced duplicate pair into the
/// resolved-existing survivor and decommissions the `/unknown` record.
///
/// Why: proves the pure planner is wired into the boot reconcile and that
/// decommission runs on the loser via the safe (no-disk) path.
/// What: seeds two `Stopped` records sharing one `source_id` (one
/// resolved-existing via a real `TempDir`, one `/unknown`), with NO live
/// tmux, runs reconcile, then asserts the `/unknown` record is
/// `Decommissioned` and the resolved one is not.
/// Test: this function IS the test.
#[tokio::test]
async fn reconcile_dedup_collapses_stopped_duplicates() {
    let dir = TempDir::new().unwrap();
    let ws_dir = TempDir::new().unwrap();
    let fake = FakeTmuxDriver::new();
    let mgr = SessionManager::new(dir.path(), fake.clone()).await.unwrap();

    let resolved = rec(
        "tm-proj-01",
        Some("proj"),
        Some(&ws_dir.path().to_path_buf()),
        ManagedSessionState::Stopped,
        10,
    );
    let unknown = rec(
        "tm-proj-02",
        Some("proj"),
        None,
        ManagedSessionState::Stopped,
        20,
    );
    let resolved_id = resolved.id;
    let unknown_id = unknown.id;
    {
        let mut store = mgr.store.write().await;
        store.upsert(resolved).await.unwrap();
        store.upsert(unknown).await.unwrap();
    }

    mgr.reconcile_on_boot(false).await.expect("reconcile");

    let unknown_after = mgr.get(&unknown_id).await.unwrap();
    assert_eq!(
        unknown_after.state,
        ManagedSessionState::Decommissioned,
        "the /unknown duplicate must be decommissioned by dedup"
    );
    let resolved_after = mgr.get(&resolved_id).await.unwrap();
    assert_ne!(
        resolved_after.state,
        ManagedSessionState::Decommissioned,
        "the resolved-existing survivor must NOT be decommissioned"
    );
    assert!(
        ws_dir.path().exists(),
        "the resolved survivor's workspace directory must remain on disk"
    );
}

/// End-to-end: two resolved-existing concurrent-worktree-style records
/// sharing one `source_id` are BOTH left untouched by reconcile dedup.
///
/// Why: this is the exact review-flagged data-loss scenario driven through the
/// full boot path, not just the pure planner — proves reconcile_on_boot never
/// decommissions (and therefore never `git worktree remove --force`s) either
/// side of a legitimate concurrent-session pair.
/// Test: this function IS the test.
#[tokio::test]
async fn reconcile_dedup_leaves_two_resolved_existing_worktrees_untouched() {
    let dir = TempDir::new().unwrap();
    let ws_a = TempDir::new().unwrap();
    let ws_b = TempDir::new().unwrap();
    let fake = FakeTmuxDriver::new();
    let mgr = SessionManager::new(dir.path(), fake.clone()).await.unwrap();

    let a = rec(
        "tm-proj-01",
        Some("proj"),
        Some(&ws_a.path().to_path_buf()),
        ManagedSessionState::Stopped,
        1,
    );
    let b = rec(
        "tm-proj-02",
        Some("proj"),
        Some(&ws_b.path().to_path_buf()),
        ManagedSessionState::Stopped,
        99,
    );
    let a_id = a.id;
    let b_id = b.id;
    {
        let mut store = mgr.store.write().await;
        store.upsert(a).await.unwrap();
        store.upsert(b).await.unwrap();
    }

    mgr.reconcile_on_boot(false).await.expect("reconcile");

    assert_ne!(
        mgr.get(&a_id).await.unwrap().state,
        ManagedSessionState::Decommissioned,
        "first concurrent worktree session must survive"
    );
    assert_ne!(
        mgr.get(&b_id).await.unwrap().state,
        ManagedSessionState::Decommissioned,
        "second concurrent worktree session must survive"
    );
    assert!(ws_a.path().exists(), "workspace A must remain on disk");
    assert!(ws_b.path().exists(), "workspace B must remain on disk");
}

/// End-to-end: a group with a LIVE tmux member is untouched by reconcile dedup.
///
/// Why: the live/authoritative-record nuance must hold through the full boot
/// path, not just the pure planner.
/// What: seeds a live record (its `tmux_name` in `seeded_names`) and a stale
/// `/unknown` sibling sharing one `source_id`; after reconcile neither is
/// decommissioned.
/// Test: this function IS the test.
#[tokio::test]
async fn reconcile_dedup_skips_live_group() {
    let dir = TempDir::new().unwrap();
    let ws_dir = TempDir::new().unwrap();
    let fake = FakeTmuxDriver::new();
    fake.seeded_names.lock().unwrap().push("tm-proj-01".into());
    let mgr = SessionManager::new(dir.path(), fake.clone()).await.unwrap();

    let live = rec(
        "tm-proj-01",
        Some("proj"),
        Some(&ws_dir.path().to_path_buf()),
        ManagedSessionState::Active,
        10,
    );
    let stale = rec(
        "tm-proj-02",
        Some("proj"),
        None,
        ManagedSessionState::Stopped,
        20,
    );
    let live_id = live.id;
    let stale_id = stale.id;
    {
        let mut store = mgr.store.write().await;
        store.upsert(live).await.unwrap();
        store.upsert(stale).await.unwrap();
    }

    mgr.reconcile_on_boot(false).await.expect("reconcile");

    assert_ne!(
        mgr.get(&live_id).await.unwrap().state,
        ManagedSessionState::Decommissioned,
        "the live record must survive"
    );
    assert_ne!(
        mgr.get(&stale_id).await.unwrap().state,
        ManagedSessionState::Decommissioned,
        "a group with a live member must NOT be deduped"
    );
}

// ---------------------------------------------------------------------
// `plan_workspace_duplicates` — exact-workspace_path collapsing (#3396).
// ---------------------------------------------------------------------

/// Mark a record built via [`rec`] as SM-owned (the workspace was
/// provisioned by the SM itself, e.g. via clone).
fn owned(mut r: SessionRecord) -> SessionRecord {
    r.workspace_owned = true;
    r
}

/// Give a record a Claude session id — same-identity evidence (#10351).
fn claude(mut r: SessionRecord, id: &str) -> SessionRecord {
    r.claude_session_id = Some(id.into());
    r
}

/// Give a record a tmux pane identity on server `server` — the other kind of
/// same-identity evidence (#10351). A renamed or re-adopted #3396 phantom
/// keeps its pane, so it carries the same pane identity as its survivor.
fn pane(mut r: SessionRecord, pane_id: &str, server: &str) -> SessionRecord {
    r.pane_id = Some(pane_id.into());
    r.tmux_server = Some(server.into());
    r
}

/// THE #3396 regression case: two non-`Decommissioned` records resolve to
/// the LITERAL SAME existing workspace directory. One's `tmux_name` is live,
/// the other's is not (its tmux session was renamed/replaced out from under
/// it). `plan_dedup` alone (proven by `plan_dedup_live_group_untouched`
/// above, whose live-group guard skips the WHOLE group when ANY member is
/// live) would never collapse this — that is exactly why the duplicate
/// persisted in #3396. `plan_workspace_duplicates` must recognise "same
/// literal path" as unambiguous and decommission the dead sibling while
/// keeping the live one.
/// Test: this function IS the test.
#[test]
fn plan_workspace_duplicates_collapses_dead_sibling_of_live_record() {
    let dir = TempDir::new().unwrap();
    let live = pane(
        rec(
            "tm-tcode-01",
            Some("proj"),
            Some(&dir.path().to_path_buf()),
            ManagedSessionState::Active,
            1,
        ),
        "%5",
        "100:1",
    );
    // #10351: the phantom is the same pane re-adopted under a new name.
    let stale = pane(
        rec(
            "tm-tm-tcode-01",
            Some("proj"),
            Some(&dir.path().to_path_buf()),
            ManagedSessionState::Stopped,
            50, // more recently "active" per the record, but must not matter —
                // the live tmux_name always wins over recency.
        ),
        "%5",
        "100:1",
    );
    let live_id = live.id;
    let stale_id = stale.id;
    let mut live_names = HashSet::new();
    live_names.insert("tm-tcode-01".to_string());

    let losers = plan_workspace_duplicates(&[live, stale], &live_names);
    assert_eq!(
        losers,
        vec![stale_id],
        "the dead-tmux_name sibling at the same literal path must be the loser"
    );
    assert!(!losers.contains(&live_id), "the live record must survive");
}

/// Two records at the same literal path, NEITHER currently live, sharing one
/// `claude_session_id`: the most recently active/created one survives
/// (mirrors `plan_dedup`'s /unknown tie-break), the other is the loser.
///
/// Why (#10351): this is the guard for the evidence rule — shared identity
/// still collapses to exactly one loser.
/// Test: this function IS the test.
#[test]
fn plan_workspace_duplicates_picks_most_recent_when_none_live() {
    let dir = TempDir::new().unwrap();
    let older = claude(
        rec(
            "tm-proj-01",
            Some("proj"),
            Some(&dir.path().to_path_buf()),
            ManagedSessionState::Stopped,
            1,
        ),
        "claude-a",
    );
    let newer = claude(
        rec(
            "tm-proj-02",
            Some("proj"),
            Some(&dir.path().to_path_buf()),
            ManagedSessionState::Stopped,
            99,
        ),
        "claude-a",
    );
    let older_id = older.id;
    let newer_id = newer.id;

    let losers = plan_workspace_duplicates(&[older, newer], &HashSet::new());
    assert_eq!(losers, vec![older_id], "the older record must be the loser");
    assert!(!losers.contains(&newer_id));
}

/// Two records at the same literal path, BOTH currently live: genuinely
/// ambiguous (two live panes in one directory) — must NOT auto-collapse,
/// since guessing a survivor risks tearing down a real, active session.
/// Test: this function IS the test.
#[test]
fn plan_workspace_duplicates_leaves_two_live_records_untouched() {
    let dir = TempDir::new().unwrap();
    let a = claude(
        rec(
            "tm-proj-01",
            Some("proj"),
            Some(&dir.path().to_path_buf()),
            ManagedSessionState::Active,
            1,
        ),
        "claude-a",
    );
    let b = claude(
        rec(
            "tm-proj-02",
            Some("proj"),
            Some(&dir.path().to_path_buf()),
            ManagedSessionState::Active,
            99,
        ),
        "claude-a",
    );
    let mut live_names = HashSet::new();
    live_names.insert("tm-proj-01".to_string());
    live_names.insert("tm-proj-02".to_string());

    let losers = plan_workspace_duplicates(&[a, b], &live_names);
    assert!(
        losers.is_empty(),
        "two simultaneously-live records at one path must be left for the operator: {losers:?}"
    );
}

/// An SM-owned record can NEVER be a loser, even when a dead unowned
/// duplicate shares its literal workspace path — the owned record is the
/// permanent survivor and the dead unowned sibling is decommissioned.
/// Test: this function IS the test.
#[test]
fn plan_workspace_duplicates_owned_record_is_permanent_survivor() {
    let dir = TempDir::new().unwrap();
    let canonical = pane(
        owned(rec(
            "tm-proj-01",
            Some("proj"),
            Some(&dir.path().to_path_buf()),
            ManagedSessionState::Stopped,
            1,
        )),
        "%3",
        "100:1",
    );
    let phantom = pane(
        rec(
            "tm-tm-proj-01",
            Some("proj"),
            Some(&dir.path().to_path_buf()),
            ManagedSessionState::Stopped,
            99, // more recent — must not matter, ownership always wins.
        ),
        "%3",
        "100:1",
    );
    let canonical_id = canonical.id;
    let phantom_id = phantom.id;

    let losers = plan_workspace_duplicates(&[canonical, phantom], &HashSet::new());
    assert_eq!(
        losers,
        vec![phantom_id],
        "the unowned duplicate must be the loser"
    );
    assert!(
        !losers.contains(&canonical_id),
        "the SM-owned record must never be a loser"
    );
}

/// An SM-owned record's duplicate is left alone while its `tmux_name` is
/// live — never decommission (and thereby kill the tmux session of) a
/// currently-active duplicate, even one that will eventually need manual
/// cleanup.
/// Test: this function IS the test.
#[test]
fn plan_workspace_duplicates_owned_record_never_kills_live_duplicate() {
    let dir = TempDir::new().unwrap();
    let canonical = pane(
        owned(rec(
            "tm-proj-01",
            Some("proj"),
            Some(&dir.path().to_path_buf()),
            ManagedSessionState::Stopped,
            1,
        )),
        "%3",
        "100:1",
    );
    let live_dupe = pane(
        rec(
            "tm-tm-proj-01",
            Some("proj"),
            Some(&dir.path().to_path_buf()),
            ManagedSessionState::Active,
            99,
        ),
        "%3",
        "100:1",
    );
    let mut live_names = HashSet::new();
    live_names.insert("tm-tm-proj-01".to_string());

    let losers = plan_workspace_duplicates(&[canonical, live_dupe], &live_names);
    assert!(
        losers.is_empty(),
        "a live duplicate must never be decommissioned, even alongside an owned record: {losers:?}"
    );
}

/// Two DIFFERENT SM-owned records sharing one literal path should never
/// structurally happen; rather than guess which is "real", the whole group
/// is left untouched.
/// Test: this function IS the test.
#[test]
fn plan_workspace_duplicates_two_owned_records_untouched() {
    let dir = TempDir::new().unwrap();
    let a = owned(rec(
        "tm-proj-01",
        Some("proj"),
        Some(&dir.path().to_path_buf()),
        ManagedSessionState::Stopped,
        1,
    ));
    let b = owned(rec(
        "tm-proj-02",
        Some("proj"),
        Some(&dir.path().to_path_buf()),
        ManagedSessionState::Stopped,
        99,
    ));
    let losers = plan_workspace_duplicates(&[a, b], &HashSet::new());
    assert!(
        losers.is_empty(),
        "two owned records at one path must never be auto-collapsed: {losers:?}"
    );
}

/// Records at DISTINCT workspace paths are never grouped, even sharing one
/// `source_id` — sanity check that grouping keys on the literal path, not
/// something coarser.
/// Test: this function IS the test.
#[test]
fn plan_workspace_duplicates_distinct_paths_untouched() {
    let dir_a = TempDir::new().unwrap();
    let dir_b = TempDir::new().unwrap();
    let a = rec(
        "tm-proj-01",
        Some("proj"),
        Some(&dir_a.path().to_path_buf()),
        ManagedSessionState::Stopped,
        1,
    );
    let b = rec(
        "tm-proj-02",
        Some("proj"),
        Some(&dir_b.path().to_path_buf()),
        ManagedSessionState::Stopped,
        99,
    );
    let losers = plan_workspace_duplicates(&[a, b], &HashSet::new());
    assert!(
        losers.is_empty(),
        "distinct paths must never be grouped: {losers:?}"
    );
}

/// A single record at a path is never a duplicate.
/// Test: this function IS the test.
#[test]
fn plan_workspace_duplicates_singleton_untouched() {
    let dir = TempDir::new().unwrap();
    let only = rec(
        "tm-proj-01",
        Some("proj"),
        Some(&dir.path().to_path_buf()),
        ManagedSessionState::Stopped,
        1,
    );
    assert!(plan_workspace_duplicates(&[only], &HashSet::new()).is_empty());
}

/// Build `n` Stopped, unowned records on one checkout, each with its own
/// Claude session id and pane (#10351).
fn concurrent_sessions_on(dir: &std::path::Path, n: usize) -> Vec<SessionRecord> {
    (0..n)
        .map(|i| {
            let r = rec(
                &format!("tm-proj-{i:02}"),
                Some("proj"),
                Some(&dir.to_path_buf()),
                ManagedSessionState::Stopped,
                i as i64,
            );
            pane(claude(r, &format!("claude-{i}")), &format!("%{i}"), "100:1")
        })
        .collect()
}

/// #10351: concurrent sessions that share one main checkout (no per-session
/// worktree, ADR-0037) carry no same-identity evidence, so none is a loser.
/// Test: this function IS the test.
#[test]
fn plan_workspace_duplicates_keeps_distinct_sessions_sharing_one_checkout() {
    let dir = TempDir::new().unwrap();
    let records = concurrent_sessions_on(dir.path(), 5);
    let losers = plan_workspace_duplicates(&records, &HashSet::new());
    assert!(
        losers.is_empty(),
        "distinct sessions on one checkout must never be losers: {losers:?}"
    );
}

/// #10351, owned-survivor arm: a dead unowned sibling with a different
/// identity from the owned record is a concurrent session, not a duplicate.
/// Test: this function IS the test.
#[test]
fn plan_workspace_duplicates_owned_survivor_keeps_a_distinct_sibling() {
    let dir = TempDir::new().unwrap();
    let canonical = claude(
        owned(rec(
            "tm-proj-01",
            Some("proj"),
            Some(&dir.path().to_path_buf()),
            ManagedSessionState::Stopped,
            1,
        )),
        "claude-a",
    );
    let sibling = claude(
        rec(
            "tm-proj-02",
            Some("proj"),
            Some(&dir.path().to_path_buf()),
            ManagedSessionState::Stopped,
            99,
        ),
        "claude-b",
    );
    let losers = plan_workspace_duplicates(&[canonical, sibling], &HashSet::new());
    assert!(
        losers.is_empty(),
        "no identity evidence, no loser: {losers:?}"
    );
}

/// #10351: a `pane_id` is unique per tmux server only, so an equal `%N` on a
/// different (or unknown) server is not same-identity evidence.
/// Test: this function IS the test.
#[test]
fn plan_workspace_duplicates_pane_id_on_another_server_is_not_evidence() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().to_path_buf();
    let a = pane(
        rec(
            "tm-proj-01",
            Some("proj"),
            Some(&path),
            ManagedSessionState::Stopped,
            1,
        ),
        "%0",
        "100:1",
    );
    let b = pane(
        rec(
            "tm-proj-02",
            Some("proj"),
            Some(&path),
            ManagedSessionState::Stopped,
            9,
        ),
        "%0",
        "200:2",
    );
    let mut c = rec(
        "tm-proj-03",
        Some("proj"),
        Some(&path),
        ManagedSessionState::Stopped,
        5,
    );
    c.pane_id = Some("%0".into());
    let losers = plan_workspace_duplicates(&[a, b, c], &HashSet::new());
    assert!(
        losers.is_empty(),
        "a pane id across servers is not evidence: {losers:?}"
    );
}

// ---------------------------------------------------------------------
// `reconcile_on_boot` — end-to-end wiring for exact-workspace duplicates.
// ---------------------------------------------------------------------

/// End-to-end #3396 regression: reconcile collapses a dead duplicate at the
/// SAME literal workspace path as a currently-live record — the exact shape
/// `plan_dedup`'s live-group guard leaves untouched forever (proven by
/// `reconcile_dedup_skips_live_group` above), which is why the #3396
/// duplicate persisted across every prior reconcile pass.
/// Test: this function IS the test.
#[tokio::test]
async fn reconcile_dedup_collapses_exact_workspace_duplicate_of_live_record() {
    let dir = TempDir::new().unwrap();
    let ws_dir = TempDir::new().unwrap();
    let fake = FakeTmuxDriver::new();
    fake.seeded_names.lock().unwrap().push("tm-tcode-01".into());
    let mgr = SessionManager::new(dir.path(), fake.clone()).await.unwrap();

    let live = pane(
        rec(
            "tm-tcode-01",
            Some("proj"),
            Some(&ws_dir.path().to_path_buf()),
            ManagedSessionState::Active,
            1,
        ),
        "%5",
        "100:1",
    );
    let stale = pane(
        rec(
            "tm-tm-tcode-01",
            Some("proj"),
            Some(&ws_dir.path().to_path_buf()),
            ManagedSessionState::Stopped,
            50,
        ),
        "%5",
        "100:1",
    );
    let live_id = live.id;
    let stale_id = stale.id;
    {
        let mut store = mgr.store.write().await;
        store.upsert(live).await.unwrap();
        store.upsert(stale).await.unwrap();
    }

    mgr.reconcile_on_boot(false).await.expect("reconcile");

    assert_eq!(
        mgr.get(&stale_id).await.unwrap().state,
        ManagedSessionState::Decommissioned,
        "the stale duplicate at the same literal path must be decommissioned"
    );
    assert_ne!(
        mgr.get(&live_id).await.unwrap().state,
        ManagedSessionState::Decommissioned,
        "the live record must survive"
    );
    assert!(
        ws_dir.path().exists(),
        "the workspace directory must remain on disk (loser was never SM-owned)"
    );
}

/// End-to-end: an SM-owned record's dead duplicate at the same literal path
/// is decommissioned by reconcile, but the owned record and its on-disk
/// workspace are never touched.
/// Test: this function IS the test.
#[tokio::test]
async fn reconcile_dedup_collapses_dead_duplicate_of_owned_record() {
    let dir = TempDir::new().unwrap();
    let ws_dir = TempDir::new().unwrap();
    let fake = FakeTmuxDriver::new();
    let mgr = SessionManager::new(dir.path(), fake.clone()).await.unwrap();

    let canonical = pane(
        owned(rec(
            "tm-proj-01",
            Some("proj"),
            Some(&ws_dir.path().to_path_buf()),
            ManagedSessionState::Stopped,
            1,
        )),
        "%3",
        "100:1",
    );
    let phantom = pane(
        rec(
            "tm-tm-proj-01",
            Some("proj"),
            Some(&ws_dir.path().to_path_buf()),
            ManagedSessionState::Stopped,
            99,
        ),
        "%3",
        "100:1",
    );
    let canonical_id = canonical.id;
    let phantom_id = phantom.id;
    {
        let mut store = mgr.store.write().await;
        store.upsert(canonical).await.unwrap();
        store.upsert(phantom).await.unwrap();
    }

    mgr.reconcile_on_boot(false).await.expect("reconcile");

    assert_eq!(
        mgr.get(&phantom_id).await.unwrap().state,
        ManagedSessionState::Decommissioned,
        "the unowned phantom duplicate must be decommissioned"
    );
    assert_ne!(
        mgr.get(&canonical_id).await.unwrap().state,
        ManagedSessionState::Decommissioned,
        "the SM-owned record must never be decommissioned by dedup"
    );
    assert!(
        ws_dir.path().exists(),
        "the owned workspace directory must remain on disk"
    );
}

/// #10351 end-to-end: five concurrent sessions that share one main checkout,
/// all Stopped and unowned, none live in tmux, each with its own Claude
/// session and pane. Boot reconcile must decommission none of them.
/// Test: this function IS the test.
#[tokio::test]
async fn reconcile_dedup_keeps_concurrent_sessions_sharing_one_checkout() {
    let dir = TempDir::new().unwrap();
    let ws_dir = TempDir::new().unwrap();
    let fake = FakeTmuxDriver::new();
    let mgr = SessionManager::new(dir.path(), fake.clone()).await.unwrap();

    let records = concurrent_sessions_on(ws_dir.path(), 5);
    let ids: Vec<ManagedSessionId> = records.iter().map(|r| r.id).collect();
    {
        let mut store = mgr.store.write().await;
        for r in records {
            store.upsert(r).await.unwrap();
        }
    }

    mgr.reconcile_on_boot(false).await.expect("reconcile");

    for id in &ids {
        assert_ne!(
            mgr.get(id).await.unwrap().state,
            ManagedSessionState::Decommissioned,
            "concurrent session {id} on the shared checkout must not be decommissioned"
        );
    }
    assert!(
        ws_dir.path().exists(),
        "the shared checkout must remain on disk"
    );
}

// ---------------------------------------------------------------------
// Fail-open: an unobservable tmux must never be read as an empty tmux.
//
// The incident these guard: two non-`Decommissioned`, unowned records shared
// the LITERAL same `workspace_path` (the main checkout, not two worktrees) and
// one of them was live and attached. That is
// `plan_workspace_duplicates`'s zero-owned / zero-live-candidates arm — it
// picks a survivor by recency and decommissions the rest — and it is reached
// only because the live one was missing from the live set. The live set was
// built by `list_sessions().unwrap_or_default()`, so any failure to observe
// tmux produced exactly that. `decommission` is irreversible: it tombstones
// the record, clears `workspace_path`, and `filter_live_sessions` hides
// `decommissioned` from every picker view, so the operator's own session
// vanished from the picker while they sat in it.
//
// Each test below makes the failure occur AT THE LIVENESS QUERY — the process
// reaches `dedup_stale_duplicates` normally and only tmux observation fails,
// so a pass cannot come from the code never reaching the step under test.
// ---------------------------------------------------------------------

/// Seed the incident shape: two unowned records at one literal existing path,
/// the first of them live in tmux, sharing one `claude_session_id`.
///
/// Why: every refusal test below needs the same fixture, and the fixture is
/// the point — a different shape would exercise a different `plan_*` arm.
/// What: returns `(manager, live_id, other_id, _workspace_tempdir)`. The
/// caller configures `fake`'s failure mode BEFORE calling
/// `dedup_stale_duplicates`. `ws_dir` is returned so the caller keeps it
/// alive: dropping it deletes the directory and flips `is_resolved_existing`.
/// Test: used by `dedup_refuses_*` and `dedup_collapses_*_when_tmux_answers`.
async fn seed_same_path_pair(
    dir: &TempDir,
    tmux: std::sync::Arc<dyn super::driver::ManagedTmuxDriver>,
) -> (SessionManager, ManagedSessionId, ManagedSessionId, TempDir) {
    let ws_dir = TempDir::new().unwrap();
    let mgr = SessionManager::new(dir.path(), tmux).await.unwrap();
    // #10351: both carry one Claude session id, so the planner WOULD pick a
    // loser here; without it the identity rule alone would protect the pair
    // and the refusal tests would pass for the wrong reason.
    let live = claude(
        rec(
            "tm-dogfood",
            Some("bobmatnyc/trusty-tools"),
            Some(&ws_dir.path().to_path_buf()),
            ManagedSessionState::Active,
            1,
        ),
        "claude-dogfood",
    );
    let other = claude(
        rec(
            "tm-dogfood-02",
            Some("bobmatnyc/trusty-tools"),
            Some(&ws_dir.path().to_path_buf()),
            ManagedSessionState::Stopped,
            900,
        ),
        "claude-dogfood",
    );
    let live_id = live.id;
    let other_id = other.id;
    {
        let mut store = mgr.store.write().await;
        store.upsert(live).await.unwrap();
        store.upsert(other).await.unwrap();
    }
    (mgr, live_id, other_id, ws_dir)
}

/// A `list_sessions()` ERROR must skip the dedup pass, not decommission.
///
/// Why: this is the arm `unwrap_or_default()` swallowed. The error is raised
/// by the liveness query itself, so the pass provably reaches it.
/// Test: this function IS the test.
#[tokio::test]
async fn dedup_refuses_when_list_sessions_fails() {
    let dir = TempDir::new().unwrap();
    let fake = FakeTmuxDriver::new();
    fake.seeded_names.lock().unwrap().push("tm-dogfood".into());
    let (mgr, live_id, other_id, _ws) = seed_same_path_pair(&dir, fake.clone()).await;

    *fake.list_sessions_should_fail.lock().unwrap() = true;
    let mut to_resume = Vec::new();
    let decommissioned = mgr
        .dedup_stale_duplicates(&mut to_resume)
        .await
        .expect("an unobservable tmux is a skip, not an error to the caller");

    assert!(
        decommissioned.is_empty(),
        "dedup decommissioned {decommissioned:?} while tmux could not be queried"
    );
    for (label, id) in [("live", live_id), ("sibling", other_id)] {
        assert_ne!(
            mgr.get(&id).await.unwrap().state,
            ManagedSessionState::Decommissioned,
            "the {label} record must survive a liveness query that failed"
        );
    }
}

/// A tmux server that cannot be STARTED must skip the pass too.
///
/// Why: `ensure_server_up` is the first half of the liveness query (#3823 /
/// #3886). Its failure means tmux was never observed, which carries exactly
/// the same weight as a failed `list-sessions`.
/// Test: this function IS the test.
#[tokio::test]
async fn dedup_refuses_when_the_tmux_server_cannot_be_started() {
    let dir = TempDir::new().unwrap();
    let fake = FakeTmuxDriver::new();
    fake.seeded_names.lock().unwrap().push("tm-dogfood".into());
    let (mgr, live_id, other_id, _ws) = seed_same_path_pair(&dir, fake.clone()).await;

    *fake.ensure_server_up_should_fail.lock().unwrap() = true;
    let mut to_resume = Vec::new();
    let decommissioned = mgr.dedup_stale_duplicates(&mut to_resume).await.unwrap();

    assert!(
        decommissioned.is_empty(),
        "dedup decommissioned {decommissioned:?} while the tmux server was unreachable"
    );
    assert_ne!(
        mgr.get(&live_id).await.unwrap().state,
        ManagedSessionState::Decommissioned
    );
    assert_ne!(
        mgr.get(&other_id).await.unwrap().state,
        ManagedSessionState::Decommissioned
    );
}

/// The tmux-absent fallback driver must not be read as "zero live sessions".
///
/// Why: this is the arm no call-site error handling could have caught, because
/// `NoopTmuxDriver::list_sessions` used to return `Ok(vec![])` — a successful
/// answer from a driver that never reached tmux. The daemon installs it
/// whenever `RealTmuxDriver::discover()` fails, which includes the #5784
/// host-state gate refusing access on a reassigned `$HOME`, not only a missing
/// binary.
/// Test: this function IS the test.
#[tokio::test]
async fn dedup_refuses_on_the_noop_driver_rather_than_reading_zero_as_dead() {
    let dir = TempDir::new().unwrap();
    let noop: std::sync::Arc<dyn super::driver::ManagedTmuxDriver> =
        std::sync::Arc::new(super::real_tmux::NoopTmuxDriver);
    let (mgr, live_id, other_id, _ws) = seed_same_path_pair(&dir, noop).await;

    let mut to_resume = Vec::new();
    let decommissioned = mgr.dedup_stale_duplicates(&mut to_resume).await.unwrap();

    assert!(
        decommissioned.is_empty(),
        "dedup decommissioned {decommissioned:?} on a driver that never reached tmux"
    );
    assert_ne!(
        mgr.get(&live_id).await.unwrap().state,
        ManagedSessionState::Decommissioned,
        "an attached session must not be tombstoned because tmux was unreachable"
    );
    assert_ne!(
        mgr.get(&other_id).await.unwrap().state,
        ManagedSessionState::Decommissioned
    );
}

/// Refusing on an unobservable tmux must not disable dedup on an observable
/// one: the same fixture, answered honestly, still collapses the dead sibling.
///
/// Why: a fail-closed guard that also blocks the legitimate path is not a fix.
/// This pins the boundary — the ONLY difference from
/// `dedup_refuses_when_list_sessions_fails` is that tmux answered.
/// Test: this function IS the test.
#[tokio::test]
async fn dedup_collapses_the_dead_sibling_when_tmux_answers() {
    let dir = TempDir::new().unwrap();
    let fake = FakeTmuxDriver::new();
    fake.seeded_names.lock().unwrap().push("tm-dogfood".into());
    let (mgr, live_id, other_id, _ws) = seed_same_path_pair(&dir, fake.clone()).await;

    let mut to_resume = Vec::new();
    let decommissioned = mgr.dedup_stale_duplicates(&mut to_resume).await.unwrap();

    assert_eq!(
        decommissioned,
        vec![other_id],
        "the dead sibling at the same literal path is still the loser"
    );
    assert_ne!(
        mgr.get(&live_id).await.unwrap().state,
        ManagedSessionState::Decommissioned,
        "the live record survives"
    );
    assert!(
        *fake.ensure_server_up_calls.lock().unwrap() >= 1,
        "the liveness query must run the server-up guard before listing"
    );
}

/// A driver whose `list_sessions` answers DEAD on the first call, then LIVE
/// from the second call onward.
///
/// Why: `plan_dedup`'s own live-group guard already refuses to select a
/// loser out of any group where a member's `tmux_name` is in the SAME
/// `live_names` snapshot used to plan — so proving the #3764 fresh re-probe
/// actually fires needs a driver whose answer CHANGES between
/// `dedup_stale_duplicates`'s one-time planning snapshot (call 1) and the
/// per-loser recheck the fix adds (call 2), not a driver simply seeded live
/// throughout.
/// What: `list_sessions` returns `[]` once, then `[live_name]` for every
/// subsequent call. `ensure_server_up` uses the trait default (`Ok(())`).
/// Test: `dedup_skips_a_plan_dedup_loser_whose_tmux_went_live_before_act`.
struct LateArrivalTmuxDriver {
    calls: Mutex<u32>,
    live_name: String,
}

impl ManagedTmuxDriver for LateArrivalTmuxDriver {
    fn create_session(&self, _name: &str, _workdir: &str) -> Result<(), ManagedError> {
        Ok(())
    }

    fn kill_session(&self, _name: &str) -> Result<(), ManagedError> {
        Ok(())
    }

    fn send_line(&self, _name: &str, _text: &str) -> Result<(), ManagedError> {
        Ok(())
    }

    fn capture(&self, _name: &str, _lines: usize) -> Result<String, ManagedError> {
        Ok(String::new())
    }

    fn list_sessions(&self) -> Result<Vec<String>, ManagedError> {
        let mut calls = self.calls.lock().unwrap();
        *calls += 1;
        if *calls == 1 {
            Ok(Vec::new())
        } else {
            Ok(vec![self.live_name.clone()])
        }
    }
}

/// A `plan_dedup` loser whose tmux session goes live between the planning
/// snapshot and the act-time recheck is NOT decommissioned (#3764).
///
/// Why: pins the fix in `dedup_stale_duplicates`'s `plan_dedup` branch —
/// before this fix that branch reached `decommission_dedup_loser` (which
/// kills by live tmux name unconditionally) with no tmux-liveness recheck at
/// all, unlike the sibling `#3396` (`workspace_dup_losers`) branch.
/// What: two `/unknown`-only records share one `source_id`; `tm-old` is
/// older so `plan_dedup` selects it as the loser and `tm-new` as the
/// survivor — both read DEAD on `LateArrivalTmuxDriver`'s first
/// `list_sessions` call, the one `dedup_stale_duplicates` uses to plan. Its
/// second call (the fresh per-loser recheck this fix adds) reports `tm-old`
/// live, so the loser must be skipped, not decommissioned.
/// Test: this function IS the test.
#[tokio::test]
async fn dedup_skips_a_plan_dedup_loser_whose_tmux_went_live_before_act() {
    let dir = TempDir::new().unwrap();
    let fake = std::sync::Arc::new(LateArrivalTmuxDriver {
        calls: Mutex::new(0),
        live_name: "tm-old".to_string(),
    });
    let mgr = SessionManager::new(dir.path(), fake.clone()).await.unwrap();

    let old = rec(
        "tm-old",
        Some("proj"),
        None,
        ManagedSessionState::Stopped,
        1,
    );
    let new = rec(
        "tm-new",
        Some("proj"),
        None,
        ManagedSessionState::Stopped,
        50,
    );
    let old_id = old.id;
    let new_id = new.id;
    {
        let mut store = mgr.store.write().await;
        store.upsert(old).await.unwrap();
        store.upsert(new).await.unwrap();
    }

    let mut to_resume = Vec::new();
    let decommissioned = mgr.dedup_stale_duplicates(&mut to_resume).await.unwrap();

    assert!(
        decommissioned.is_empty(),
        "the loser's tmux session went live before the destructive call and must be \
         skipped: {decommissioned:?}"
    );
    assert_ne!(
        mgr.get(&old_id).await.unwrap().state,
        ManagedSessionState::Decommissioned,
        "a loser whose tmux session is live at act time must survive"
    );
    assert_ne!(
        mgr.get(&new_id).await.unwrap().state,
        ManagedSessionState::Decommissioned,
        "the survivor was never a loser"
    );
}

/// A terminal record whose tmux session is LIVE is left terminal.
///
/// Why: the contradiction is real and reported, but its cause is ambiguous —
/// it is either a wrongly-tombstoned session or the #2777 case of a correctly
/// decommissioned session whose pane lingers as a bare shell the operator may
/// be attached to. Reviving on liveness would resurrect every one of the
/// latter, so `reconcile_on_boot` logs and moves on. This pins that choice so
/// a future change to auto-revive is a deliberate one.
/// Test: this function IS the test.
#[tokio::test]
async fn reconcile_never_revives_a_terminal_record_with_a_live_session() {
    let dir = TempDir::new().unwrap();
    let ws_dir = TempDir::new().unwrap();
    let fake = FakeTmuxDriver::new();
    fake.seeded_names
        .lock()
        .unwrap()
        .push("tm-lingering".into());
    let mgr = SessionManager::new(dir.path(), fake.clone()).await.unwrap();

    let tombstone = rec(
        "tm-lingering",
        Some("proj"),
        Some(&ws_dir.path().to_path_buf()),
        ManagedSessionState::Decommissioned,
        1,
    );
    let tombstone_id = tombstone.id;
    mgr.store.write().await.upsert(tombstone).await.unwrap();

    mgr.reconcile_on_boot(false).await.expect("reconcile");

    assert_eq!(
        mgr.get(&tombstone_id).await.unwrap().state,
        ManagedSessionState::Decommissioned,
        "a live tmux session must not silently revive a terminal record"
    );
}

/// The contradiction is REPORTED — the warning is the whole operator-facing
/// value of leaving the record terminal.
///
/// Why (PR #5856 review, finding 2): the test above executes the `warn!` block
/// but asserts nothing about it, so inverting the `live_names.contains` check
/// or deleting the block outright left it green. A record that is silently
/// left broken is not the designed behavior; a record that is left broken AND
/// named, with the call that fixes it, is.
/// What: captures the reconcile pass through the crate's existing
/// [`trusty_common::log_buffer::LogBufferLayer`] entry point — the pattern
/// `ensure_managed_config_dir_emits_the_frozen_skill_warning` and
/// `log_reload_fallback_separates_corruption_from_a_transient_error` already
/// use — and asserts the line's level, the record it names, and the remedy it
/// carries. `with_subscriber` rather than `with_default` because the call
/// under test is a future: it attaches the dispatcher to each poll instead of
/// to one synchronous closure. Sound here because the `warn!` is emitted
/// inline in `reconcile_on_boot`'s own record loop, on the task that awaits
/// it — a `tokio::spawn`ed emitter would escape this and every other
/// thread-local capture (#5846).
/// Test: this function IS the test.
#[tokio::test]
#[serial_test::serial]
async fn reconcile_warns_that_a_terminal_record_has_a_live_tmux_session() {
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    // #4181/#4931: `tracing` short-circuits every macro on a process-global
    // MAX_LEVEL that starts at OFF and is raised only by a GLOBAL default
    // subscriber, which a thread-local dispatcher is not. One entry point owns
    // raising it for the whole binary.
    crate::test_support::enable_event_capture();

    let dir = TempDir::new().unwrap();
    let ws_dir = TempDir::new().unwrap();
    let fake = FakeTmuxDriver::new();
    fake.seeded_names
        .lock()
        .unwrap()
        .push("tm-lingering".into());
    let mgr = SessionManager::new(dir.path(), fake.clone()).await.unwrap();

    let tombstone = rec(
        "tm-lingering",
        Some("proj"),
        Some(&ws_dir.path().to_path_buf()),
        ManagedSessionState::Decommissioned,
        1,
    );
    let tombstone_id = tombstone.id;
    mgr.store.write().await.upsert(tombstone).await.unwrap();

    let buffer = trusty_common::log_buffer::LogBuffer::new(64);
    let subscriber = tracing_subscriber::registry().with(
        trusty_common::log_buffer::LogBufferLayer::new(buffer.clone()),
    );
    mgr.reconcile_on_boot(false)
        .with_subscriber(subscriber)
        .await
        .expect("reconcile");

    let lines = buffer.tail(64);
    let line = lines
        .iter()
        .find(|l| l.contains("terminal record has a LIVE tmux session"))
        .unwrap_or_else(|| {
            panic!(
                "reconcile left `tm-lingering` terminal while its tmux session was live and \
                 said nothing — the operator has no way to learn the picker is hiding a \
                 session they are sitting in. Captured lines: {lines:#?}"
            )
        });
    assert!(
        line.contains("WARN"),
        "a hidden-but-live session must not be logged below WARN: {line}"
    );
    assert!(
        line.contains(&tombstone_id.to_string()),
        "the warning must name the record so `reactivate` can be aimed at it: {line}"
    );
    assert!(
        line.contains("/reactivate"),
        "the warning must carry the call that resolves the contradiction: {line}"
    );
}

/// A tmux that cannot be observed must not mark a live session `Stopped`
/// (PR #5856 review, finding 1).
///
/// Why: `dedup_stale_duplicates` was not the only fail-open in this file.
/// `reconcile_on_boot` built its live set with
/// `list_sessions().unwrap_or_else(warn, Vec::new)`, which reads an
/// unobservable tmux as an empty one — every running session falls through to
/// the "gone" arm and is marked `Stopped`, and under `auto_resume` each is
/// queued for a relaunch it does not need. `auto_resume = true` here so the
/// queueing half is exercised, not just the state write.
/// What: the failure is raised AT the liveness query, so the pass provably
/// reaches it. `report.stopped` and the driver's `create_cwd_calls` are the
/// load-bearing assertions — against the pre-fix code the record's own state
/// reads `Active` at the end anyway, because auto-resume respawned the session
/// it had just wrongly stopped. The last assertion pins the other half of the
/// fix: the skip is not an early return, so the dedup / deploy-validate /
/// auto-resume tail still runs (dedup's own `ensure_server_up` is the
/// observable proof it was reached).
/// Test: this function IS the test.
#[tokio::test]
async fn reconcile_refuses_to_stop_sessions_when_tmux_cannot_be_observed() {
    let dir = TempDir::new().unwrap();
    let ws_dir = TempDir::new().unwrap();
    let fake = FakeTmuxDriver::new();
    fake.seeded_names.lock().unwrap().push("tm-attached".into());
    let mgr = SessionManager::new(dir.path(), fake.clone()).await.unwrap();

    let live = rec(
        "tm-attached",
        Some("proj"),
        Some(&ws_dir.path().to_path_buf()),
        ManagedSessionState::Active,
        1,
    );
    let live_id = live.id;
    mgr.store.write().await.upsert(live).await.unwrap();

    *fake.list_sessions_should_fail.lock().unwrap() = true;
    let report = mgr
        .reconcile_on_boot(true)
        .await
        .expect("an unobservable tmux is a skip, not an error to the caller");

    assert!(
        report.stopped.is_empty(),
        "an attached session was reported gone because tmux could not be queried; that list \
         is also the auto-resume queue, so every entry is relaunched next: {:?}",
        report.stopped
    );
    let created = fake.create_cwd_calls.lock().unwrap().clone();
    assert!(
        created.is_empty(),
        "auto-resume respawned a session tmux was never asked about — the operator's own \
         pane gets a fresh launch on top of the one they are sitting in: {created:?}"
    );
    assert_eq!(
        mgr.get(&live_id).await.unwrap().state,
        ManagedSessionState::Active,
        "the record must be left exactly as it was found"
    );
    assert!(
        report.adopted.is_empty() && report.external_adopted.is_empty(),
        "a tmux that never answered cannot have produced a session to adopt"
    );
    assert!(
        *fake.ensure_server_up_calls.lock().unwrap() >= 2,
        "the skip must not be an early return: reconcile's own liveness query and the dedup \
         pass in its tail each run the server-up guard, so the tail was never reached"
    );
}
