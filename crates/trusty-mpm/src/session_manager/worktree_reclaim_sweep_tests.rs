//! Tests for the survey and the fresh-recheck delete loop (#2919).
//!
//! Why: the first cut of this feature had three pre-delete "re-checks" that ALL
//! survived mutation testing — deleting every one of them left 31/31 tests
//! green. They re-asked the survey's own captured inputs, so re-asking changed
//! nothing, and the one test that claimed to cover them fed the same `in_use`
//! to the survey, which blocked the candidate during classification so the
//! delete loop never executed at all. Its name asserted the opposite of what it
//! did.
//!
//! What: every re-check gets (a) a direct unit test of its branch in
//! [`recheck_before_delete`], and (b) a loop test whose probes CHANGE the
//! workspace between the survey and the delete — a session attaching, a
//! `git worktree lock`, a file appearing, a pull request reopening. That second
//! shape is the only one that exercises a re-check, and each of these tests
//! fails if its re-check is removed.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use super::*;
// #7889: the sweep itself now calls `classify_with_landed_content`; these tests
// exercise the eight-argument entry point, which is the pre-#7889 behaviour.
use crate::session_manager::worktree_reclaim::classify;

use crate::session_manager::worktree_git_fixture::GitWorktreeFixture;
use crate::session_manager::worktree_ownership::{AgentDelegationState, AgentWorktreeOwner};
use crate::session_manager::worktree_reclaim_claim::{ClaimLiveness, WorkspaceClaim};

/// Put the worktree in the state a merged PR leaves behind: one commit, pushed.
///
/// The file write is required rather than incidental — `commit_all_and_push`
/// runs a real `git commit`, which refuses an empty commit.
fn land(path: &Path) {
    std::fs::write(path.join("landed.rs"), "// landed\n").expect("write landed file");
    GitWorktreeFixture::commit_all_and_push(path, "landed");
}

fn merged(pr: u64) -> BranchPrState {
    BranchPrState::Merged { pr }
}

/// A PR index naming one branch as merged.
fn merged_index(branch: &str, pr: u64) -> PrIndex {
    PrIndex::from_json(
        &format!(r#"[{{"number": {pr}, "headRefName": "{branch}", "state": "MERGED"}}]"#),
        400,
    )
}

/// An empty claim set with no caller — nothing claims anything (#6806).
fn nobody() -> LiveClaims {
    LiveClaims::default()
}

/// A keep-list that keeps nothing — the default everywhere gate 0 is not the
/// subject. A function rather than a value because `FreshProbes::keep_list` is
/// a PROBE since #6927: the delete loop re-reads it per candidate.
fn no_keeps() -> KeepList {
    KeepList::default()
}

/// 🔴 #7652 critic round: an UNATTRIBUTED tree nested under a live foreign
/// session's project-root claim is refused by the survey's classification AND
/// by the pre-delete re-check, for every spelling of "the sentinel names
/// nobody".
///
/// Why: #7652 let gate 2 permit a foreign project-root claim over a nested tree
/// because the sentinel attributes the tree instead. An absent, empty, garbage
/// or unreadable sentinel attributes nothing, so the live claim is the only
/// ownership evidence left. Fails on `e21a6ba0b`, where every row classifies
/// `Reclaimable` and the re-check agrees.
#[test]
fn worktree_7652_an_unattributed_tree_under_a_live_foreign_claim_is_refused() {
    use crate::session_manager::decommission::WORKTREE_SENTINEL_FILE;
    use crate::session_manager::worktree_reclaim_claim::ClaimState;
    use crate::session_manager::worktree_registry::Admission;

    let fx = GitWorktreeFixture::new();
    let claims = LiveClaims {
        claims: vec![WorkspaceClaim::with_liveness(
            "tm-project-root-7652",
            &fx.repo,
            ClaimLiveness::Live,
        )],
        ..LiveClaims::default()
    };
    let valid = crate::session_manager::worktree_ownership::sentinel_payload_bytes(
        crate::session_manager::record::ManagedSessionId::new(),
    );
    // (label, sentinel bytes, deny read access)
    let rows: [(&str, Option<Vec<u8>>, bool); 4] = [
        ("absent", None, false),
        ("empty", Some(Vec::new()), false),
        ("garbage", Some(b"{not json".to_vec()), false),
        ("unreadable", Some(valid), true),
    ];
    for (label, bytes, deny) in rows {
        let wt = fx.add_worktree(&format!("unattributed-{label}-7652"));
        land(&wt);
        let sentinel = wt.join(WORKTREE_SENTINEL_FILE);
        if let Some(bytes) = bytes {
            std::fs::write(&sentinel, bytes).expect("write sentinel");
        }
        let _restore =
            deny.then(|| crate::session_manager::worktree_git_fixture::deny_all(&sentinel));
        let claim = claims.claim_state(&wt);
        assert!(
            matches!(claim, ClaimState::ForeignNested { .. }),
            "{label}: premise — gate 2 sees a foreign project-root claim: {claim:?}"
        );
        let v = classify(
            &wt,
            Admission::Admitted,
            &claim,
            &merged(7652),
            &inspect_dirt,
            &no_agents,
            &claims.owners,
            &no_keeps(),
        );
        assert!(!v.is_reclaimable(), "{label}: survey classified {v:?}");
        let reason = recheck_before_delete(
            &wt,
            &no_keeps(),
            Some(&claims),
            &merged(7652),
            &no_agents,
            None,
        )
        .unwrap_or_else(|| panic!("{label}: the pre-delete re-check permitted the removal"));
        assert!(reason.contains("nothing attributes"), "{label}: {reason}");
    }
}

/// 🔴 #7652 critic round 2: gate 4c still fires when the INVOKING session also
/// claims the enclosing checkout.
///
/// Why: `merged_pr_reclaim` passes the invoking session's id, and two managed
/// sessions in one checkout both register it as their workspace — the routine
/// operator path, not an edge case. While `CallerNested` outranked
/// `ForeignNested`, the caller's own claim discarded the live foreign one, gate
/// 4c never saw a `ForeignNested` state, and an unattributed tree that
/// `origin/main` refused at gate 2 was classified `Reclaimable` and deleted.
/// Fails on `b174cf3cd`: the premise assertion reports `CallerNested`, the
/// survey classifies the row reclaimable, and the re-check permits the removal.
#[test]
fn worktree_7652_gate_4c_survives_a_caller_claim_on_the_same_checkout() {
    use crate::session_manager::worktree_reclaim_claim::ClaimState;
    use crate::session_manager::worktree_registry::Admission;

    let fx = GitWorktreeFixture::new();
    let claims = LiveClaims {
        claims: vec![
            WorkspaceClaim::with_liveness("tm-caller-7652", &fx.repo, ClaimLiveness::Live),
            WorkspaceClaim::with_liveness("tm-foreign-7652", &fx.repo, ClaimLiveness::Live),
        ],
        caller: Some("tm-caller-7652".to_string()),
        ..LiveClaims::default()
    };
    // No sentinel is written, so nothing attributes this tree to anyone.
    let wt = fx.add_worktree("caller-and-foreign-7652");
    land(&wt);

    let claim = claims.claim_state(&wt);
    assert!(
        matches!(claim, ClaimState::ForeignNested { .. }),
        "premise — the caller's own claim must not hide the foreign one: {claim:?}"
    );
    let v = classify(
        &wt,
        Admission::Admitted,
        &claim,
        &merged(7652),
        &inspect_dirt,
        &no_agents,
        &claims.owners,
        &no_keeps(),
    );
    assert!(!v.is_reclaimable(), "the survey classified {v:?}");
    let reason = recheck_before_delete(
        &wt,
        &no_keeps(),
        Some(&claims),
        &merged(7652),
        &no_agents,
        None,
    )
    .expect("the pre-delete re-check permitted the removal");
    assert!(reason.contains("nothing attributes"), "{reason}");
    assert!(reason.contains("tm-foreign-7652"), "{reason}");
}

/// A delegation registry that has never heard of any agent (#5661).
///
/// The REFUSING answer, used as the default here for the same reason
/// `worktree_reclaim_tests` uses it: every fixture below is session-owned, so
/// the strictest agent probe must leave its verdict untouched.
fn no_agents(_: &AgentWorktreeOwner) -> AgentDelegationState {
    AgentDelegationState::Unknown
}

/// A registry that reports the owning agent as still working (#5661).
fn agent_live(_: &AgentWorktreeOwner) -> AgentDelegationState {
    AgentDelegationState::Live
}

/// A PR index naming one branch as having an OPEN pull request.
fn open_index(branch: &str, pr: u64) -> PrIndex {
    PrIndex::from_json(
        &format!(r#"[{{"number": {pr}, "headRefName": "{branch}", "state": "OPEN"}}]"#),
        400,
    )
}

// ---------------------------------------------------------------------------
// recheck_before_delete — one test per refusal branch
// ---------------------------------------------------------------------------

#[test]
fn recheck_refuses_when_the_live_set_cannot_be_read() {
    // THE fail-closed case. An unanswerable liveness question must never
    // resolve to "nothing claims it" — that is the fail-open shape that would
    // delete a live session's worktree during a store outage.
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("unreadable-2919");
    land(&path);
    let reason = recheck_before_delete(&path, &no_keeps(), None, &merged(1), &no_agents, None)
        .expect("an unreadable live set must refuse");
    assert!(reason.contains("could not be re-read"), "{reason}");
}

#[test]
fn recheck_refuses_a_worktree_a_session_claims_now() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("claimed-now-2919");
    land(&path);
    let reason = recheck_before_delete(
        &path,
        &no_keeps(),
        Some(&LiveClaims::foreign(vec![WorkspaceClaim::new(
            "tm-other-01",
            &path,
        )])),
        &merged(1),
        &no_agents,
        None,
    )
    .expect("a claimed worktree must refuse");
    assert!(reason.contains("claims this workspace now"), "{reason}");
    assert!(
        reason.contains("tm-other-01"),
        "names the claimant: {reason}"
    );
}

/// #6806: the re-check agrees with gate 2 rather than contradicting it. A
/// worktree the CALLER alone claims — nested inside the workspace its own
/// session record holds — was refused here too, so a candidate could never
/// survive both. Fails on `origin/main`.
#[test]
fn recheck_permits_a_worktree_claimed_only_by_the_calling_session() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("caller-claimed-6806");
    land(&path);
    let claims = LiveClaims {
        claims: vec![WorkspaceClaim::new("tm-client-03", &fx.repo)],
        caller: Some("tm-client-03".to_string()),
        owners: Default::default(),
    };
    assert_eq!(
        recheck_before_delete(
            &path,
            &no_keeps(),
            Some(&claims),
            &merged(1),
            &no_agents,
            None
        ),
        None,
        "the caller's own claim on the enclosing workspace must not refuse"
    );
}

#[test]
fn recheck_refuses_a_worktree_locked_after_the_survey() {
    // `git worktree lock` is the operator's explicit "do not remove this". The
    // survey's `Admission` was computed before the lock existed, so this
    // re-check is what notices it. Since #4732 the remover ALSO refuses a
    // locked worktree, but that is a second line of defence: this pass must
    // never propose the candidate in the first place.
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("locked-2919");
    land(&path);
    assert!(
        recheck_before_delete(
            &path,
            &no_keeps(),
            Some(&nobody()),
            &merged(1),
            &no_agents,
            None
        )
        .is_none(),
        "precondition: the worktree is reclaimable before the lock"
    );
    fx.lock_worktree(&path);
    let reason = recheck_before_delete(
        &path,
        &no_keeps(),
        Some(&nobody()),
        &merged(1),
        &no_agents,
        None,
    )
    .expect("a locked worktree must refuse");
    assert!(reason.contains("git-locked"), "{reason}");
}

#[test]
fn recheck_refuses_a_path_git_no_longer_lists() {
    // A plain subdirectory of the checkout: git resolves the repository but
    // does not list this path as a worktree.
    let fx = GitWorktreeFixture::new();
    let plain = fx.repo.join("not-a-worktree");
    std::fs::create_dir_all(&plain).expect("mkdir");
    let reason = recheck_before_delete(
        &plain,
        &no_keeps(),
        Some(&nobody()),
        &merged(1),
        &no_agents,
        None,
    )
    .expect("an unlisted path must refuse");
    assert!(reason.contains("no longer lists"), "{reason}");
}

#[test]
fn recheck_refuses_when_git_cannot_be_queried() {
    // Outside any repository, git answers nothing — which must refuse, not
    // pass for lack of a contradiction.
    let tmp = tempfile::tempdir().expect("tempdir");
    let reason = recheck_before_delete(
        tmp.path(),
        &no_keeps(),
        Some(&nobody()),
        &merged(1),
        &no_agents,
        None,
    )
    .expect("an unqueryable path must refuse");
    assert!(reason.contains("could not be queried"), "{reason}");
}

#[test]
fn recheck_refuses_a_worktree_that_lost_its_ownership_marker() {
    // Parked outside `.worktrees/`, carrying no sentinel, and not in the
    // harness agent store: `remove_session_worktree` refuses it, so approving
    // it would report a removal that never happened.
    //
    // #6561 moved the `.claude/worktrees/` shape out of this case — it is now
    // tier 3 of `removal_permitted` and the remover does act on it. The shape
    // asserted on here is the one that still carries no ownership mark at all.
    let fx = GitWorktreeFixture::new();
    let parent = fx.repo.join("elsewhere");
    let path = fx.add_worktree_at(&parent, "unowned-2919");
    let reason = recheck_before_delete(
        &path,
        &no_keeps(),
        Some(&nobody()),
        &merged(1),
        &no_agents,
        None,
    )
    .expect("an unowned worktree must refuse");
    assert!(reason.contains("ownership marker"), "{reason}");
}

#[test]
fn recheck_refuses_when_the_pr_is_no_longer_merged() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("reopened-2919");
    land(&path);
    // #7771 (f): unpublished work, so only a merged PR could vouch for it.
    GitWorktreeFixture::commit_unpushed(&path);
    for state in [
        BranchPrState::Open { pr: 2 },
        BranchPrState::ClosedUnmerged { pr: 2 },
        BranchPrState::NoPr,
        BranchPrState::Unknown,
    ] {
        let reason = recheck_before_delete(
            &path,
            &no_keeps(),
            Some(&nobody()),
            &state,
            &no_agents,
            None,
        )
        .unwrap_or_else(|| panic!("{state:?} must refuse"));
        assert!(reason.contains("no longer a merge"), "{reason}");
    }
}

#[test]
fn recheck_refuses_a_worktree_dirtied_after_the_survey() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("dirtied-2919");
    land(&path);
    assert!(
        recheck_before_delete(
            &path,
            &no_keeps(),
            Some(&nobody()),
            &merged(1),
            &no_agents,
            None
        )
        .is_none(),
        "precondition: clean before the write"
    );
    std::fs::write(path.join("appeared.rs"), "fn main() {}\n").expect("write");
    let reason = recheck_before_delete(
        &path,
        &no_keeps(),
        Some(&nobody()),
        &merged(1),
        &no_agents,
        None,
    )
    .expect("a dirtied worktree must refuse");
    assert!(reason.contains("unsaved work"), "{reason}");
}

#[test]
fn recheck_refuses_a_worktree_an_agent_claimed_after_the_survey() {
    // #5661 through the TOCTOU boundary. The survey saw an ordinary session
    // worktree; an agent is dispatched into it, stamping its sentinel, while the
    // survey is still walking bytes. Only the re-read adjacent to the deletion
    // can see that — this fails if the agent gate is dropped from
    // `recheck_before_delete` and kept only in `classify`.
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("agent-race-5661");
    land(&path);
    assert!(
        recheck_before_delete(
            &path,
            &no_keeps(),
            Some(&nobody()),
            &merged(1),
            &no_agents,
            None
        )
        .is_none(),
        "precondition: permitted before the agent claims it"
    );
    GitWorktreeFixture::stamp_agent_sentinel(&path, "agent-arrived-mid-sweep");
    let reason = recheck_before_delete(
        &path,
        &no_keeps(),
        Some(&nobody()),
        &merged(1),
        &agent_live,
        None,
    )
    .expect("a tree an agent claimed mid-sweep must refuse");
    assert!(reason.contains("agent-arrived-mid-sweep"), "{reason}");
}

#[test]
fn reclaim_remove_mode_spares_a_live_agents_merged_worktree() {
    // End to end, through the exact chain `tm session prune-worktrees
    // --merged-prs --force` takes: survey, then the delete loop. Before #5661
    // this removed the directory and its branch while the agent was working in
    // it, which is what destroyed three agents' work on 2026-08-15/16.
    let fx = GitWorktreeFixture::new();
    let parent = fx.repo.join(".claude").join("worktrees");
    let path = fx.add_worktree_at(&parent, "live-agent-sweep-5661");
    land(&path);
    GitWorktreeFixture::stamp_agent_sentinel(&path, "agent-still-working");
    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &no_keeps,
            agent_state: &agent_live,
            in_use_now: &|| Some(nobody()),
            index_for: &|_: &Path| merged_index("wt/live-agent-sweep-5661", 5661),
        },
        ReclaimMode::Remove,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );
    assert_eq!(
        out.survey.reclaimable, 0,
        "a live agent's worktree must never be advertised: {out:?}"
    );
    assert!(
        out.removed.is_empty(),
        "removed a live agent's tree: {out:?}"
    );
    assert!(path.exists(), "and the directory must still be there");
}

#[test]
fn survey_discloses_a_live_agents_spared_worktree() {
    // #5829. #5661 stopped the deletion; it did not make the operator aware of
    // it. Through the same `--merged-prs --force` chain, the run reported
    // `reclaimed 0 worktree(s)` and nothing else — identical output to a run
    // that found nothing to do — so neither the operator nor a reviewer could
    // tell the guard had fired, or which agent it fired for.
    //
    // This exercises the guarded branch directly: gate 4 is the only gate that
    // yields `BlockedByAgent`, and `agent_owned` is folded from exactly that
    // verdict, so the assertion below fails unless gate 4 both refused AND
    // recorded why.
    let fx = GitWorktreeFixture::new();
    let parent = fx.repo.join(".claude").join("worktrees");
    let path = fx.add_worktree_at(&parent, "spared-agent-5829");
    land(&path);
    GitWorktreeFixture::stamp_agent_sentinel(&path, "agent-mid-task-5829");
    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &no_keeps,
            agent_state: &agent_live,
            in_use_now: &|| Some(nobody()),
            index_for: &|_: &Path| merged_index("wt/spared-agent-5829", 5829),
        },
        ReclaimMode::Remove,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );
    assert!(
        out.removed.is_empty(),
        "removed a live agent's tree: {out:?}"
    );
    assert!(path.exists(), "the directory must still be there");
    let disclosed = out.survey.agent_owned.join("\n");
    assert_eq!(
        out.survey.agent_owned.len(),
        1,
        "the spared worktree must be reported exactly once: {disclosed}"
    );
    assert!(
        disclosed.contains("spared-agent-5829"),
        "the disclosure must name the worktree: {disclosed}"
    );
    assert!(
        disclosed.contains("agent-mid-task-5829"),
        "and the agent it was spared for: {disclosed}"
    );
}

#[test]
fn survey_discloses_nothing_when_no_agent_was_spared() {
    // The complement: a reclaimable worktree owned by nobody must still be
    // removed, and must not appear in the spared list. Without this, a fix that
    // reported every candidate as agent-owned — or one that refused everything —
    // would satisfy the test above.
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("no-agent-5829");
    land(&path);
    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &no_keeps,
            agent_state: &no_agents,
            in_use_now: &|| Some(nobody()),
            // `add_worktree` names the branch `session/<name>`, unlike
            // `add_worktree_at`'s `wt/<name>`.
            index_for: &|_: &Path| merged_index("session/no-agent-5829", 5830),
        },
        ReclaimMode::Remove,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );
    assert!(
        out.survey.agent_owned.is_empty(),
        "nothing was agent-owned: {out:?}"
    );
    assert_eq!(
        out.removed.len(),
        1,
        "the sweep must still reclaim: {out:?}"
    );
    assert!(!path.exists(), "and the directory must be gone");
}

#[test]
fn recheck_permits_a_clean_merged_owned_worktree() {
    // The permit path must be reachable, or every refusal test above would pass
    // against a function that refuses unconditionally.
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("permitted-2919");
    land(&path);
    assert_eq!(
        recheck_before_delete(
            &path,
            &no_keeps(),
            Some(&nobody()),
            &merged(1),
            &no_agents,
            None
        ),
        None
    );
}

// ---------------------------------------------------------------------------
// Survey
// ---------------------------------------------------------------------------

#[test]
fn survey_reports_a_merged_worktree_as_reclaimable() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("survey-2919");
    land(&path);
    let s = survey_with_index(
        &fx.repos_root,
        &nobody(),
        &|_: &Path| merged_index("session/survey-2919", 21),
        &no_agents,
        SurveyBudget::default(),
        false,
        &KeepList::default(),
        &[],
    );
    let found = s
        .candidates
        .iter()
        .find(|c| c.path == path)
        .unwrap_or_else(|| panic!("survey missed {}", path.display()));
    assert_eq!(found.verdict, ReclaimVerdict::Reclaimable { pr: 21 });
    assert_eq!(s.reclaimable, 1);
    assert!(s.total_bytes > 0);
}

/// #7267, the reported defect end to end: a worktree left on `<branch>-r2` by
/// a review round, whose pull request merged under `<branch>`.
///
/// Why: `prune-worktrees --merged-prs --force` reclaimed 0 of 11 stale trees
/// because the lookup keyed on the exact branch name. On `origin/main` this
/// candidate comes back blocked at gate 5 with "no pull request found for this
/// branch"; the index resolves it by round stem, with no network call.
#[test]
fn survey_reclaims_a_round_sibling_of_a_merged_pr() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("survey-7267-r2");
    land(&path);
    let s = survey_with_index(
        &fx.repos_root,
        &nobody(),
        // The pull request merged under the pre-round name.
        &|_: &Path| merged_index("session/survey-7267", 71),
        &no_agents,
        SurveyBudget::default(),
        false,
        &KeepList::default(),
        &[],
    );
    let found = s
        .candidates
        .iter()
        .find(|c| c.path == path)
        .unwrap_or_else(|| panic!("survey missed {}", path.display()));
    assert_eq!(found.verdict, ReclaimVerdict::Reclaimable { pr: 71 });
}

/// The other half of #7267: a branch with no merged pull request under ANY
/// stem is still refused, so the widening did not become a sweep.
#[test]
fn survey_still_blocks_a_branch_no_merged_pr_relates_to() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("survey-7267-none");
    land(&path);
    // #7771 (f): unpublished work, so only a merged PR could vouch for it.
    GitWorktreeFixture::commit_unpushed(&path);
    let s = survey_with_index(
        &fx.repos_root,
        &nobody(),
        &|_: &Path| merged_index("session/somebody-else", 72),
        &no_agents,
        SurveyBudget::default(),
        false,
        &KeepList::default(),
        &[],
    );
    let found = s
        .candidates
        .iter()
        .find(|c| c.path == path)
        .unwrap_or_else(|| panic!("survey missed {}", path.display()));
    assert!(
        !found.verdict.is_reclaimable(),
        "an unrelated merged PR must not vouch for this tree: {:?}",
        found.verdict
    );
}

/// #6806, the reported defect end to end: a session surveying from inside its
/// own workspace must reclaim the merged worktrees it created under it. On
/// `origin/main` every one of these came back `gate 2 (liveness)`.
#[test]
fn survey_reclaims_a_worktree_claimed_only_by_the_calling_session() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("caller-survey-6806");
    land(&path);
    let claims = LiveClaims {
        claims: vec![WorkspaceClaim::new("tm-client-03", &fx.repo)],
        caller: Some("tm-client-03".to_string()),
        owners: Default::default(),
    };
    let s = survey_with_index(
        &fx.repos_root,
        &claims,
        &|_: &Path| merged_index("session/caller-survey-6806", 61),
        &no_agents,
        SurveyBudget::default(),
        false,
        &KeepList::default(),
        &[],
    );
    let found = s
        .candidates
        .iter()
        .find(|c| c.path == path)
        .unwrap_or_else(|| panic!("survey missed {}", path.display()));
    assert_eq!(found.verdict, ReclaimVerdict::Reclaimable { pr: 61 });
}

/// The other half: the same worktree, claimed by a DIFFERENT live session, is
/// still refused — and the refusal names that session and denies it is the
/// caller (#6806 closure criterion 2).
///
/// #7652: the claim is on THE WORKTREE, not on the project checkout above it. A
/// project-root claim is evidence about the project, and obeying it as a veto
/// blocked every nested worktree of every project another session had open;
/// `worktree_7652_a_foreign_project_root_claim_no_longer_blocks_a_nested_worktree`
/// owns that case. The protection this test is about is unchanged.
#[test]
fn survey_still_blocks_a_worktree_a_foreign_session_claims() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("foreign-survey-6806");
    land(&path);
    let claims = LiveClaims {
        claims: vec![WorkspaceClaim::new("tm-other-01", &path)],
        caller: Some("tm-client-03".to_string()),
        owners: Default::default(),
    };
    let s = survey_with_index(
        &fx.repos_root,
        &claims,
        &|_: &Path| merged_index("session/foreign-survey-6806", 62),
        &no_agents,
        SurveyBudget::default(),
        false,
        &KeepList::default(),
        &[],
    );
    let found = s
        .candidates
        .iter()
        .find(|c| c.path == path)
        .unwrap_or_else(|| panic!("survey missed {}", path.display()));
    let ReclaimVerdict::Blocked { gate, reason } = &found.verdict else {
        panic!("expected a gate-2 refusal, got {:?}", found.verdict);
    };
    assert_eq!(*gate, ReclaimGate::Liveness);
    assert!(
        reason.contains("tm-other-01"),
        "names the claimant: {reason}"
    );
    assert!(
        reason.contains("not the calling session"),
        "denies it is the caller: {reason}"
    );
    // #6507's disclosure carries the same text to the operator.
    assert!(
        s.blocked_reasons
            .iter()
            .any(|r| r.contains("tm-other-01") && r.contains("gate 2 (liveness)")),
        "{:?}",
        s.blocked_reasons
    );
}

/// The live #6507 shape end to end: a branch whose TWO commits squash-merged
/// into one, with the remote branch pruned, is reclaimable.
///
/// Why this needs the survey rather than a `classify` unit test: the refusal
/// came from gate 6's real [`inspect_dirt`] probe, which `classify`'s tests
/// stub out. Reproduced against the live worktree
/// `.claude/worktrees/agent-aaa8224037483f135` (PR #6705, squash commit
/// `7933d406d`) on 2026-09-03, where the survey said
/// `holds unsaved work: 0 uncommitted/untracked file(s), 2 unpushed commit(s)`
/// for a tree whose work was entirely on `main`.
#[test]
fn survey_reclaims_a_worktree_whose_two_commits_squash_merged_as_one() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("squash-6507");
    fx.squash_merge_commits_to_origin(&path, &["first.rs", "second.rs"]);
    let s = survey_with_index(
        &fx.repos_root,
        &nobody(),
        &|_: &Path| merged_index("session/squash-6507", 6705),
        &no_agents,
        SurveyBudget::default(),
        false,
        &KeepList::default(),
        &[],
    );
    let found = s
        .candidates
        .iter()
        .find(|c| c.path == path)
        .unwrap_or_else(|| panic!("survey missed {}", path.display()));
    assert_eq!(
        found.verdict,
        ReclaimVerdict::Reclaimable { pr: 6705 },
        "a squash-merged branch whose upstream is pruned holds nothing unsaved; \
         blocked_reasons was {:?}",
        s.blocked_reasons
    );
}

/// Every refusal names its gate, and a failed lookup names gate 5 (#6507).
///
/// Why: `agent_owned` disclosed gate 4 alone, so a plain `Blocked` reached no
/// field of the prune reply and no log line — which is how the worktree above
/// sat unreclaimed while three verification passes attributed its refusal, by
/// elimination, to the wrong gate.
#[test]
fn survey_names_the_gate_that_blocked_each_candidate() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("blocked-6507");
    land(&path);
    let s = survey_with_index(
        &fx.repos_root,
        &nobody(),
        &|_: &Path| PrIndex::unavailable_because("gh exited 4: gh auth login".to_string()),
        &no_agents,
        SurveyBudget::default(),
        false,
        &KeepList::default(),
        &[],
    );
    let line = s
        .blocked_reasons
        .iter()
        .find(|l| l.starts_with(&format!("{}: ", path.display())))
        .unwrap_or_else(|| {
            panic!(
                "every non-reclaimable candidate owes a line; got {:?}",
                s.blocked_reasons
            )
        });
    assert_eq!(
        line,
        &format!(
            "{}: blocked at gate 5 (pull-request state): the pull-request lookup failed: \
             gh exited 4: gh auth login",
            path.display()
        )
    );
    // #6507: the two lists partition the blocked set — an agent-held candidate
    // is disclosed by `agent_owned` alone, so the sum is what may never
    // disagree with the count. Both are folded in one pass.
    assert_eq!(
        s.blocked_reasons.len() + s.agent_owned.len(),
        s.blocked,
        "the disclosed lines and the blocked count are folded from one pass and \
         may never disagree"
    );
}

#[test]
fn survey_excludes_a_worktree_trusty_mpm_cannot_remove() {
    // #2919 HIGH: a worktree the remover would refuse used to be classified
    // `Reclaimable` and counted into `reclaimable_bytes`, so `tm doctor`
    // advertised a command that then failed and left them on disk. On the
    // machine this was measured on that is most of the 1.1 TiB.
    //
    // #6561 retargeted the fixture: the `.claude/worktrees/` store is now a
    // shape the remover DOES act on, so the shape that must still be excluded
    // is one carrying no ownership mark at all.
    let fx = GitWorktreeFixture::new();
    let parent = fx.repo.join("elsewhere");
    let path = fx.add_worktree_at(&parent, "harness-2919");
    let s = survey_with_index(
        &fx.repos_root,
        &nobody(),
        &|_: &Path| merged_index("wt/harness-2919", 55),
        &no_agents,
        SurveyBudget::default(),
        false,
        &KeepList::default(),
        &[],
    );
    let found = s
        .candidates
        .iter()
        .find(|c| c.path == path)
        .expect("listed");
    assert!(
        !found.verdict.is_reclaimable(),
        "a worktree the remover would refuse must not be advertised: {:?}",
        found.verdict
    );
    assert_eq!(
        s.reclaimable_bytes, 0,
        "its bytes must not be counted as reclaimable"
    );
}

/// #7771 reverses the #6556 critic round's survey-level refusal: a live agent
/// in such a tree holds the harness lock, which condition (a) reads, so a tree
/// with no owner file, no lock and no process in it is offered.
///
/// Fails before #7771: the candidate is blocked with "names no owner".
#[test]
fn worktree_7771_survey_offers_an_unattributed_agent_store_worktree() {
    let fx = GitWorktreeFixture::new();
    let parent = fx.repo.join(".claude").join("worktrees");
    let path = fx.add_worktree_at(&parent, "agent-6561");
    land(&path);
    let s = survey_with_index(
        &fx.repos_root,
        &nobody(),
        &|_: &Path| merged_index("wt/agent-6561", 759),
        &no_agents,
        SurveyBudget::default(),
        false,
        &KeepList::default(),
        &[],
    );
    let found = s
        .candidates
        .iter()
        .find(|c| c.path == path)
        .unwrap_or_else(|| panic!("survey missed {}", path.display()));
    // #7771 superseded this refusal: an unattributed, unlocked, merged, clean
    // agent-store tree with no process in it IS offered.
    assert!(
        found.verdict.is_reclaimable(),
        "a merged, clean, unlocked tree with no owner file is reclaimable: {:?}",
        found.verdict
    );
    assert_eq!(s.reclaimable, 1);
}

#[test]
fn survey_past_its_classify_deadline_reclaims_nothing() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("deadline-2919");
    land(&path);
    let s = survey_with_index(
        &fx.repos_root,
        &nobody(),
        &|_: &Path| merged_index("session/deadline-2919", 40),
        &no_agents,
        SurveyBudget {
            measure: Some(std::time::Duration::ZERO),
            classify: Some(std::time::Instant::now() - std::time::Duration::from_secs(1)),
        },
        false,
        &KeepList::default(),
        &[],
    );
    assert!(!s.candidates.is_empty(), "candidates must still be listed");
    assert_eq!(s.reclaimable, 0, "an out-of-time survey approves nothing");
    assert_eq!(s.blocked, s.candidates.len());
}

#[test]
fn survey_past_its_measure_deadline_still_classifies() {
    // The two budgets are separate on purpose: byte measurement costs minutes
    // and classification costs seconds, so an expired MEASURE deadline must
    // still leave a usable verdict rather than blocking everything.
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("measure-2919");
    land(&path);
    let s = survey_with_index(
        &fx.repos_root,
        &nobody(),
        &|_: &Path| merged_index("session/measure-2919", 41),
        &no_agents,
        SurveyBudget {
            measure: Some(std::time::Duration::ZERO),
            classify: None,
        },
        false,
        &KeepList::default(),
        &[],
    );
    let found = s
        .candidates
        .iter()
        .find(|c| c.path == path)
        .expect("listed");
    assert!(found.verdict.is_reclaimable(), "{:?}", found.verdict);
    assert_eq!(found.bytes, None, "bytes must be unmeasured");
    assert!(s.unmeasured > 0, "and disclosed as unmeasured");
}

// ---------------------------------------------------------------------------
// The reclaim loop — probes that change state BETWEEN survey and delete
// ---------------------------------------------------------------------------

#[test]
fn reclaim_report_mode_removes_nothing() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("report-2919");
    land(&path);
    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &no_keeps,
            agent_state: &no_agents,
            in_use_now: &|| Some(nobody()),
            index_for: &|_: &Path| merged_index("session/report-2919", 30),
        },
        ReclaimMode::Report,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );
    assert_eq!(out.survey.reclaimable, 1, "it IS reclaimable…");
    assert!(out.removed.is_empty(), "…but Report mode removed it");
    assert!(path.exists());
}

/// 🔴 #7232: a dry run must LIST a merged, clean worktree whose only claimant
/// is a session that no longer exists.
///
/// Why: the store tombstones records, so a `deleted` record for the adopted
/// pane `tm-bobmatnyc` — holding the org-level path
/// `~/trusty-mpm-projects/bobmatnyc` — sat above every project on the machine.
/// `tm session prune-worktrees --merged-prs` reported "would remove 0" and
/// named that one session on every candidate, in seven repositories. Fails on
/// `ad64460e8`, where gate 2 reads the claim as `Foreign` and blocks.
#[test]
fn a_dead_sessions_claim_does_not_block_the_dry_run() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("dead-claim-7232");
    land(&path);
    // The incident's shape: the claim covers the whole repository root, so it
    // covers every worktree beneath it.
    let dead = LiveClaims::foreign(vec![WorkspaceClaim::with_liveness(
        "51786c9c-478f-5b3f-83a7-cbe63e3d5958",
        &fx.repo,
        ClaimLiveness::SessionGone,
    )]);
    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &no_keeps,
            agent_state: &no_agents,
            in_use_now: &|| Some(dead.clone()),
            index_for: &|_: &Path| merged_index("session/dead-claim-7232", 32),
        },
        ReclaimMode::Report,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );
    assert_eq!(
        out.survey.reclaimable, 1,
        "a tombstoned session's claim must not block reclaim: {:?}",
        out.survey.blocked_reasons
    );
    assert!(out.removed.is_empty(), "Report mode still removes nothing");
    assert!(path.exists());
}

/// The other half: the same fixture with a LIVE claimant is still blocked, so
/// #7232 cannot have widened into "claims no longer count".
///
/// #7652: the claim names the worktree itself rather than the checkout above it,
/// which is the shape that still vetoes. Liveness is what this test varies.
#[test]
fn a_live_sessions_claim_still_blocks_the_dry_run() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("live-claim-7232");
    land(&path);
    let live = LiveClaims::foreign(vec![WorkspaceClaim::with_liveness(
        "tm-other-01",
        &path,
        ClaimLiveness::Live,
    )]);
    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &no_keeps,
            agent_state: &no_agents,
            in_use_now: &|| Some(live.clone()),
            index_for: &|_: &Path| merged_index("session/live-claim-7232", 33),
        },
        ReclaimMode::Report,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );
    assert_eq!(out.survey.reclaimable, 0);
    assert!(
        out.survey
            .blocked_reasons
            .iter()
            .any(|r| r.contains("tm-other-01")),
        "{:?}",
        out.survey.blocked_reasons
    );
    assert!(path.exists());
}

#[test]
fn reclaim_remove_mode_refuses_a_worktree_claimed_after_the_survey() {
    // The candidate passes classification (nothing claimed it at survey time),
    // then a session attaches before the delete. Only the fresh re-read can
    // catch that — this fails if the liveness re-check is removed.
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("claim-race-2919");
    land(&path);
    let calls = RefCell::new(0usize);
    let claimed = path.clone();
    let in_use_now = || {
        let mut n = calls.borrow_mut();
        *n += 1;
        // Call 1 is the survey's snapshot; every later call is a per-candidate
        // re-read inside the delete loop.
        if *n == 1 {
            Some(nobody())
        } else {
            // #6806: a session OTHER than the caller — the claim that must
            // still refuse.
            Some(LiveClaims::foreign(vec![WorkspaceClaim::new(
                "tm-other-01",
                claimed.clone(),
            )]))
        }
    };
    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &no_keeps,
            agent_state: &no_agents,
            in_use_now: &in_use_now,
            index_for: &|_: &Path| merged_index("session/claim-race-2919", 31),
        },
        ReclaimMode::Remove,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );
    assert_eq!(out.survey.reclaimable, 1, "must reach the delete loop");
    assert!(
        out.removed.is_empty(),
        "removed a claimed worktree: {out:?}"
    );
    assert_eq!(out.refused_at_recheck.len(), 1);
    assert!(path.exists());
}

#[test]
fn reclaim_remove_mode_refuses_a_worktree_dirtied_after_the_survey() {
    // Work appears in the worktree between the survey and the delete. This
    // fails if the dirt re-check is removed.
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("dirt-race-2919");
    land(&path);
    let calls = RefCell::new(0usize);
    let to_dirty = path.clone();
    let in_use_now = || {
        let mut n = calls.borrow_mut();
        *n += 1;
        if *n > 1 {
            std::fs::write(to_dirty.join("rescued.rs"), "fn main() {}\n").expect("write");
        }
        Some(nobody())
    };
    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &no_keeps,
            agent_state: &no_agents,
            in_use_now: &in_use_now,
            index_for: &|_: &Path| merged_index("session/dirt-race-2919", 32),
        },
        ReclaimMode::Remove,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );
    assert_eq!(out.survey.reclaimable, 1, "must reach the delete loop");
    assert!(out.removed.is_empty(), "destroyed new work: {out:?}");
    assert!(path.join("rescued.rs").exists(), "the work must survive");
}

#[test]
fn reclaim_remove_mode_refuses_a_worktree_locked_after_the_survey() {
    // The operator runs `git worktree lock` mid-sweep. This fails if the git
    // re-check is removed. Since #4732 the remover would also refuse, but the
    // sweep must not get that far — a candidate it proposes and then cannot
    // remove is a reported near-miss, not a clean pass.
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("lock-race-2919");
    land(&path);
    let calls = RefCell::new(0usize);
    let locked_path = path.clone();
    let repo = fx.repo.clone();
    let in_use_now = || {
        let mut n = calls.borrow_mut();
        *n += 1;
        if *n > 1 {
            let _ = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["worktree", "lock"])
                .arg(&locked_path)
                .output();
        }
        Some(nobody())
    };
    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &no_keeps,
            agent_state: &no_agents,
            in_use_now: &in_use_now,
            index_for: &|_: &Path| merged_index("session/lock-race-2919", 33),
        },
        ReclaimMode::Remove,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );
    assert_eq!(out.survey.reclaimable, 1, "must reach the delete loop");
    assert!(out.removed.is_empty(), "deleted a locked worktree: {out:?}");
    assert!(path.exists());
}

#[test]
fn reclaim_remove_mode_refuses_when_the_pr_reopens_after_the_survey() {
    // The branch's PR is merged at survey time and open by delete time — a
    // reused branch. This fails if the delete loop reuses the survey's index
    // instead of rebuilding it.
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("pr-race-2919");
    land(&path);
    let index_calls = RefCell::new(0usize);
    let index = |_: &Path| {
        let mut n = index_calls.borrow_mut();
        *n += 1;
        if *n == 1 {
            merged_index("session/pr-race-2919", 34)
        } else {
            open_index("session/pr-race-2919", 35)
        }
    };
    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &no_keeps,
            agent_state: &no_agents,
            in_use_now: &|| Some(nobody()),
            index_for: &index,
        },
        ReclaimMode::Remove,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );
    assert_eq!(out.survey.reclaimable, 1, "must reach the delete loop");
    assert!(out.removed.is_empty(), "deleted a reopened branch: {out:?}");
    assert!(path.exists());
}

#[test]
fn reclaim_remove_mode_refuses_when_the_live_set_cannot_be_read() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("unreadable-race-2919");
    land(&path);
    let calls = RefCell::new(0usize);
    let in_use_now = || {
        let mut n = calls.borrow_mut();
        *n += 1;
        if *n == 1 { Some(nobody()) } else { None }
    };
    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &no_keeps,
            agent_state: &no_agents,
            in_use_now: &in_use_now,
            index_for: &|_: &Path| merged_index("session/unreadable-race-2919", 36),
        },
        ReclaimMode::Remove,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );
    assert_eq!(out.survey.reclaimable, 1, "must reach the delete loop");
    assert!(out.removed.is_empty(), "deleted on an unknown live set");
    assert!(path.exists());
}

/// Gate 0 is re-asked at the delete, not only at the survey (#6927).
///
/// Why: the sweep is unbounded and has exceeded 600 s over 46 worktrees. An
/// operator who adds a keep-list entry while it runs means it for the
/// candidates still queued; before this the survey's one read was the only
/// read, so those candidates were deleted anyway.
#[test]
fn recheck_refuses_a_worktree_keep_listed_after_the_survey() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("recheck-keep-6927");
    land(&path);
    // Permitted by every other re-check — only the keep-list refuses it.
    assert!(
        recheck_before_delete(
            &path,
            &no_keeps(),
            Some(&nobody()),
            &merged(1),
            &no_agents,
            None
        )
        .is_none(),
        "the fixture must otherwise be deletable, or this test proves nothing"
    );
    let keeps = KeepList::from_patterns(&[path.to_string_lossy().to_string()]);
    let reason =
        recheck_before_delete(&path, &keeps, Some(&nobody()), &merged(1), &no_agents, None)
            .expect("a keep-listed worktree must be refused at the delete");
    assert!(
        reason.contains("keep-list"),
        "the refusal must name the operator's own decision: {reason}"
    );
}

/// A keep-list that stopped PARSING mid-sweep refuses every remaining
/// candidate (#6927).
#[test]
fn recheck_refuses_when_the_keep_list_cannot_be_read() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("recheck-unreadable-6927");
    land(&path);
    let broken = KeepList::unreadable("config YAML error at /x/config.yaml: bad");
    let reason = recheck_before_delete(
        &path,
        &broken,
        Some(&nobody()),
        &merged(1),
        &no_agents,
        None,
    )
    .expect("an unreadable keep-list must refuse the delete");
    assert!(
        reason.contains("could not be read"),
        "the refusal must say the config is broken: {reason}"
    );
}

/// The whole loop, with the keep-list changing between survey and delete
/// (#6927).
///
/// Why: the direct unit test above proves the branch; only this shape proves
/// the LOOP re-reads. A probe that answered once and was reused would classify
/// the candidate reclaimable and then delete it.
#[test]
fn reclaim_remove_mode_refuses_a_worktree_keep_listed_after_the_survey() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("reclaim-keep-6927");
    land(&path);
    // The first read — the survey's — keeps nothing, so the candidate is
    // approved. Every read after it names the worktree.
    let reads = RefCell::new(0usize);
    let keep_list = || {
        let mut n = reads.borrow_mut();
        *n += 1;
        if *n == 1 {
            KeepList::default()
        } else {
            KeepList::from_patterns(&[path.to_string_lossy().to_string()])
        }
    };
    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &keep_list,
            agent_state: &no_agents,
            in_use_now: &|| Some(nobody()),
            index_for: &|_: &Path| merged_index("session/reclaim-keep-6927", 41),
        },
        ReclaimMode::Remove,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );
    assert_eq!(
        out.survey.reclaimable, 1,
        "the survey must approve it, or the delete loop never runs: {out:?}"
    );
    assert!(
        out.removed.is_empty(),
        "deleted a keep-listed worktree: {out:?}"
    );
    assert!(path.exists(), "the directory must still be there");
    assert_eq!(out.refused_at_recheck.len(), 1, "{out:?}");
    assert!(
        out.refused_at_recheck[0].contains("keep-list"),
        "the refusal must name the keep-list: {:?}",
        out.refused_at_recheck
    );
    assert!(
        *reads.borrow() >= 2,
        "the delete loop must RE-READ the keep-list, not reuse the survey's answer"
    );
}

/// A keep-list the operator wrote but the config parser could not read must
/// stop the sweep, not be treated as an empty list (#6927).
///
/// Why this is the regression and not a nicety: `TrustyToolsConfig::load` goes
/// through `crate_config::load_or_default`, which warns and returns `Default`
/// on ANY YAML error — including a typo in a section the keep-list has nothing
/// to do with. `disk` then reads `None`, the patterns are `[]`, and
/// `tm session prune-worktrees --merged-prs` deleted a worktree the operator
/// had explicitly vetoed, leaving one `warn!` line behind. The fixture below is
/// exactly that: a valid `disk.keep_list` entry naming the worktree, plus a
/// malformed unrelated value.
///
/// This test fails against the pre-fix loader — the worktree is deleted.
#[test]
fn a_malformed_config_refuses_to_reclaim_a_merged_clean_worktree() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("keep-config-6927");
    land(&path);

    // The operator's own config: the worktree IS on the keep-list, and an
    // unrelated key is a typo. `auto_resume` is a bool.
    let home = tempfile::tempdir().expect("tempdir");
    let config = trusty_common::crate_config::crate_config_path_at(
        home.path(),
        crate::core::trusty_tools_config::CRATE_NAME,
    );
    std::fs::create_dir_all(config.parent().expect("parent")).expect("mkdir");
    std::fs::write(
        &config,
        format!(
            "disk:\n  keep_list:\n    - {}\nauto_resume: not-a-boolean\n",
            path.display()
        ),
    )
    .expect("write config");

    let keep_list = || crate::core::trusty_tools_config::load_disk_keep_list_at(home.path());
    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &keep_list,
            agent_state: &no_agents,
            in_use_now: &|| Some(nobody()),
            index_for: &|_: &Path| merged_index("session/keep-config-6927", 43),
        },
        ReclaimMode::Remove,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );

    assert!(
        path.exists(),
        "a vetoed worktree was deleted because its keep-list would not parse: {out:?}"
    );
    assert!(out.removed.is_empty(), "{out:?}");
    assert_eq!(
        out.survey.reclaimable, 0,
        "an unreadable keep-list must make nothing reclaimable: {out:?}"
    );
    let blocked = format!("{:?}", out.survey.blocked_reasons);
    assert!(
        blocked.contains("could not be read"),
        "the operator must be told their config is what stopped the sweep: {blocked}"
    );
}

#[test]
fn reclaim_remove_mode_reclaims_a_clean_merged_worktree() {
    // The destructive path must actually work, or every refusal test above
    // would pass against a loop that never deletes.
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("reclaim-2919");
    land(&path);
    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &no_keeps,
            agent_state: &no_agents,
            in_use_now: &|| Some(nobody()),
            index_for: &|_: &Path| merged_index("session/reclaim-2919", 37),
        },
        ReclaimMode::Remove,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );
    assert_eq!(out.removed, vec![path.clone()], "outcome: {out:?}");
    assert!(!path.exists(), "the directory must be gone");
    assert!(out.removed_bytes > 0);
    assert!(out.removal_failed.is_empty());
}

/// A scanned path replaced by a symlink to another registered worktree, after
/// every other gate passed, is refused and the target is untouched (#8782).
///
/// Why: once git no longer lists the scanned path, `git worktree remove
/// --force` matches it by its resolved path and removes the worktree the
/// symlink points at. The swap lands in the guard's claim read, the last read
/// before git. Fails on `e3503272d`, which deletes the target's unsaved work.
#[test]
fn a_merged_pr_path_replaced_by_a_symlink_is_not_removed() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("symlinked-8782");
    land(&path);
    let other = fx.add_worktree("other-8782");
    std::fs::write(other.join("work.rs"), "// unsaved\n").expect("write");
    let entries = |dir: &Path| -> Vec<std::ffi::OsString> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .map(|d| d.flatten().map(|e| e.file_name()).collect())
            .unwrap_or_default();
        names.sort();
        names
    };
    let before = entries(&other);
    let calls = RefCell::new(0usize);
    let in_use_now = || {
        let mut n = calls.borrow_mut();
        *n += 1;
        // Read 1 is the survey's, 2 the re-check's, 3 the guard's.
        if *n == 3 {
            std::fs::remove_dir_all(&path).expect("remove the scanned tree");
            let pruned = std::process::Command::new("git")
                .arg("-C")
                .arg(&fx.repo)
                .args(["worktree", "prune"])
                .status()
                .expect("run git worktree prune");
            assert!(pruned.success(), "git worktree prune: {pruned}");
            std::os::unix::fs::symlink(&other, &path).expect("symlink");
        }
        Some(nobody())
    };
    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &no_keeps,
            agent_state: &no_agents,
            in_use_now: &in_use_now,
            index_for: &|_: &Path| merged_index("session/symlinked-8782", 38),
        },
        ReclaimMode::Remove,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );
    assert_eq!(*calls.borrow(), 3, "the swap must land in the guard's read");
    assert_eq!(entries(&other), before, "the symlink's target was touched");
    assert!(out.removed.is_empty(), "{out:?}");
    assert!(
        out.refused_at_recheck
            .iter()
            .any(|r| r.contains("no longer resolves to the scanned worktree")),
        "{out:?}"
    );
}

/// A worktree a live process was launched from is spared, merged and clean
/// though it is (#7504).
///
/// Why this is the discriminating shape: the fixture is byte-for-byte the one
/// `reclaim_remove_mode_reclaims_a_clean_merged_worktree` above DELETES. The
/// only difference is the launch directory, so the test cannot pass for any
/// reason other than the gate — and deleting the gate from
/// `reclaim_scoped` makes it fail by deleting the directory.
#[test]
fn reclaim_remove_mode_spares_a_worktree_a_process_was_launched_from() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("launched-from-7504");
    land(&path);
    // A process sitting one level inside the tree — the `cargo run` shape.
    let inside = vec![path.join("crates")];
    std::fs::create_dir_all(&inside[0]).expect("create the launch directory");

    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &inside,
            cwd_holder: &|_| None,
            keep_list: &no_keeps,
            agent_state: &no_agents,
            in_use_now: &|| Some(nobody()),
            index_for: &|_: &Path| merged_index("session/launched-from-7504", 7504),
        },
        ReclaimMode::Remove,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );

    assert!(
        path.exists(),
        "the daemon deleted the directory it was launched from: {out:?}"
    );
    assert!(out.removed.is_empty(), "outcome: {out:?}");
    let refused = format!("{:?}", out.refused_at_recheck);
    assert!(
        refused.contains("launched from inside"),
        "the refusal must be REPORTED, not silent: {refused}"
    );
}

/// Kills and reaps the child it holds when dropped, so a failed assertion does
/// not leak a `sleep` into the host.
struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A worktree an UNREGISTERED live process stands in is spared (#7540).
///
/// Why this is the discriminating shape: the fixture is the one
/// `reclaim_remove_mode_reclaims_a_clean_merged_worktree` deletes, nothing
/// claims it, and the sweep's own launch directories are empty. The only thing
/// standing between it and `git worktree remove --force` is a real `sleep`
/// whose cwd is inside the tree — the unmanaged-shell shape. Removing the
/// `cwd_holder` re-ask from the last-moment guard deletes the directory.
#[test]
fn reclaim_remove_mode_spares_a_worktree_an_unregistered_process_stands_in() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("live-cwd-7540");
    land(&path);
    let inside = path.join("crates");
    std::fs::create_dir_all(&inside).expect("create the process's cwd");
    let child = KillOnDrop(
        std::process::Command::new("sleep")
            .arg("120")
            .current_dir(&inside)
            .spawn()
            .expect("spawn an unregistered process inside the worktree"),
    );

    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &crate::session_manager::worktree_liveness::process_holding,
            keep_list: &no_keeps,
            agent_state: &no_agents,
            in_use_now: &|| Some(nobody()),
            index_for: &|_: &Path| merged_index("session/live-cwd-7540", 7540),
        },
        ReclaimMode::Remove,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );

    assert!(
        path.exists(),
        "the sweep deleted a tree a live process stands in: {out:?}"
    );
    assert!(out.removed.is_empty(), "outcome: {out:?}");
    let refused = format!("{:?}", out.refused_at_recheck);
    // A host with no working `lsof` refuses every removal by design (ADR-0045);
    // where the probe runs, the refusal must name the process it found. The
    // unavailable arms are matched on `run_cwd_probe`'s exact refusal prefixes.
    let probe_unavailable = [
        "could not run `lsof` to check for live processes:",
        "`lsof` timed out after ",
    ]
    .iter()
    .any(|prefix| refused.contains(prefix))
        || (refused.contains("`lsof` exited ")
            && refused.contains(" while checking for live processes:"));
    assert!(
        probe_unavailable || refused.contains(&format!("pid {} ", child.0.id())),
        "the refusal must name the unregistered process: {refused}"
    );
}

/// The repository's own main checkout is never removed (#7504).
///
/// Why a direct re-check test rather than a loop one: the survey's ownership gate
/// already blocks a main checkout (it carries no trusty-mpm marker), so a loop
/// test could never reach the deletion and would pass with the guard gone. This
/// asserts the arm that is the last line of defence if any earlier gate is ever
/// widened.
#[test]
fn recheck_refuses_the_repositorys_main_checkout() {
    let fx = GitWorktreeFixture::new();

    let reason = recheck_before_delete(
        &fx.repo,
        &no_keeps(),
        Some(&nobody()),
        &merged(7505),
        &no_agents,
        None,
    )
    .unwrap_or_else(|| panic!("{} is the main checkout and must refuse", fx.repo.display()));
    assert!(
        reason.contains("main checkout"),
        "the refusal must name what it protected: {reason}"
    );
}

#[test]
fn reclaim_leaves_classification_unbounded() {
    // A human waiting on `--merged-prs` wants a correct answer, not a fast one.
    // A partial classification on the DESTRUCTIVE path silently shrinks what
    // gets reclaimed. #7884 bounds MEASUREMENT only — see the sibling test.
    assert!(SurveyBudget::for_reclaim().classify.is_none());
}

/// 🔴 #7884: the reclaim pass's byte-measurement phase is BOUNDED.
///
/// Why: that walk covers every file under every worktree, `target/` included,
/// and the module's own note records it exceeding 600 s over 46 worktrees. Run
/// unbounded on the destructive path it is the observed hang:
/// `prune-worktrees --merged-prs` sat 6+ minutes at 0.01 s CPU under 12
/// concurrent `rustc` processes, and once dropped the connection outright.
/// Measurement decides nothing — an unmeasured candidate is already reported as
/// `None`, not zero — so the bound cannot shrink what gets reclaimed. Fails on
/// `0f2bd5134`, where `reclaim_scoped` passes `SurveyBudget::unbounded()`
/// and `measure` is `None`.
#[test]
fn worktree_7884_the_reclaim_pass_bounds_its_measurement_phase() {
    let budget = SurveyBudget::for_reclaim();
    let measure = budget
        .measure
        .expect("the destructive path must not walk bytes without a deadline");
    assert_eq!(measure, super::RECLAIM_MEASURE_BUDGET);
    assert!(
        measure <= std::time::Duration::from_secs(300),
        "the bound must be well inside the client's own request timeout, or it \
         is not a bound the operator ever sees: {measure:?}"
    );
    // `for_reclaim` has exactly one call site — `reclaim_scoped`, the
    // destructive entry point — and `unbounded` no longer exists, so the
    // constructor's value IS the value that path runs under.
}

/// END-TO-END probe against a REAL worktree store (#2919 acceptance criterion).
///
/// Why: 51 green unit tests, 8 caught mutations, and 24 green CI checks all
/// passed while `gh` was being invoked with a flag it does not have, so the
/// feature classified NOTHING as reclaimable and the delete loop never ran
/// once. Every one of those signals is blind to "the survey works but always
/// returns zero", because zero is also the correct answer for a workspace with
/// nothing to reclaim. Only running it against a real store distinguishes them.
///
/// What: surveys `TM_2919_E2E_ROOT` and prints the real counts. It ASSERTS that
/// pull-request state resolved for at least one worktree — that is the
/// assertion the `-C` bug would have failed, and it does not depend on the
/// store happening to contain a reclaimable worktree today.
///
/// Opt-in by env var because it needs an authenticated `gh` and a real
/// multi-worktree store; it is a reproducible harness for the reviewer, not a
/// CI gate. Run it with:
///
/// ```text
/// TM_2919_E2E_ROOT=~/trusty-mpm-projects \
///   cargo test -p trusty-mpm --lib e2e_survey_against_a_real_store -- --nocapture
/// ```
#[test]
fn e2e_survey_against_a_real_store() {
    let Ok(root) = std::env::var("TM_2919_E2E_ROOT") else {
        eprintln!("skipping: set TM_2919_E2E_ROOT to run the end-to-end probe");
        return;
    };
    let root = std::path::PathBuf::from(root);
    let started = std::time::Instant::now();
    // Byte measurement is bounded here (a full walk of a real ~1 TiB store
    // exceeds ten minutes and is not what this probe is proving); CLASSIFY is
    // deliberately unbounded, because classification is the thing under test.
    let budget = SurveyBudget {
        measure: Some(std::time::Duration::from_secs(20)),
        classify: None,
    };
    // #7259: against the real `gh`-backed index — the `survey` wrapper that
    // used to bind it lost its production caller and went with it.
    let s = survey_with_index(
        &root,
        &nobody(),
        &PrIndex::from_gh,
        &no_agents,
        budget,
        true,
        &KeepList::default(),
        &[],
    );
    println!("--- #2919 e2e survey of {} ---", root.display());
    println!("elapsed           = {:?}", started.elapsed());
    println!("candidates        = {}", s.candidates.len());
    println!("reclaimable       = {}", s.reclaimable);
    println!(
        "reclaimable_bytes = {} (across {} of {} measured)",
        s.reclaimable_bytes, s.reclaimable_measured, s.reclaimable
    );
    println!("total_bytes       = {}", s.total_bytes);
    println!(
        "pr_state_unknown  = {} (of which not_inspected = {}, lookup-unresolved = {})",
        s.pr_state_unknown,
        s.not_inspected,
        s.pr_state_unknown.saturating_sub(s.not_inspected)
    );
    println!("unmeasured        = {}", s.unmeasured);
    for c in s.candidates.iter().filter(|c| c.verdict.is_reclaimable()) {
        println!(
            "RECLAIMABLE {} branch={:?} pr={:?} bytes={:?}",
            c.path.display(),
            c.branch,
            c.pr,
            c.bytes
        );
    }
    assert!(!s.candidates.is_empty(), "the store must hold worktrees");
    assert!(
        s.pr_state_unknown < s.candidates.len(),
        "pull-request state resolved for NONE of {} worktrees — this is exactly \
         the signature of the `gh -C` argv bug, where every call failed and every \
         branch blocked",
        s.candidates.len()
    );
}

#[test]
fn survey_measures_reclaimable_worktrees_before_blocked_ones() {
    // Under a budget too small for everything, the RECLAIMABLE worktree must be
    // the one that gets measured. Observed against the real store before this
    // ordering existed: 5 reclaimable worktrees and `reclaimable_bytes = 0`,
    // because the budget was spent on 264 blocked ones first.
    let fx = GitWorktreeFixture::new();
    let reclaimable = fx.add_worktree("measure-order-reclaimable-2919");
    land(&reclaimable);
    // A second worktree that classification will BLOCK (its PR is open).
    let blocked = fx.add_worktree("measure-order-blocked-2919");
    land(&blocked);

    let rows = r#"[
      {"number": 60, "headRefName": "session/measure-order-reclaimable-2919", "state": "MERGED"},
      {"number": 61, "headRefName": "session/measure-order-blocked-2919", "state": "OPEN"}
    ]"#;
    let s = survey_with_index(
        &fx.repos_root,
        &nobody(),
        &|_: &Path| PrIndex::from_json(rows, 400),
        &no_agents,
        SurveyBudget::default(),
        false,
        &KeepList::default(),
        &[],
    );
    let r = s
        .candidates
        .iter()
        .find(|c| c.path == reclaimable)
        .expect("listed");
    assert!(r.verdict.is_reclaimable(), "{:?}", r.verdict);
    assert!(
        r.bytes.is_some() && s.reclaimable_bytes > 0,
        "the reclaimable worktree must carry real bytes, got {:?} / total {}",
        r.bytes,
        s.reclaimable_bytes
    );

    // And with an ALREADY-EXPIRED budget nothing is measured, so the ordering
    // cannot be mistaken for "reclaimable ones ignore the deadline".
    let starved = survey_with_index(
        &fx.repos_root,
        &nobody(),
        &|_: &Path| PrIndex::from_json(rows, 400),
        &no_agents,
        SurveyBudget {
            measure: Some(std::time::Duration::ZERO),
            classify: None,
        },
        false,
        &KeepList::default(),
        &[],
    );
    assert_eq!(starved.reclaimable_bytes, 0);
    assert!(starved.unmeasured > 0, "and it is disclosed as unmeasured");
}

#[test]
fn survey_discloses_a_partially_measured_reclaimable_set() {
    // Ordering reclaimable-first does NOT remove the degradation, it only moves
    // it. Measured against the real store: one 17.8 GiB worktree ate the whole
    // 20 s budget and 4 of 5 reclaimable worktrees still came back unmeasured,
    // so `reclaimable_bytes` was one worktree's size wearing the set's label.
    // `reclaimable_measured` is what makes that visible.
    let fx = GitWorktreeFixture::new();
    for n in ["partial-a-2919", "partial-b-2919"] {
        let p = fx.add_worktree(n);
        land(&p);
    }
    let rows = r#"[
      {"number": 70, "headRefName": "session/partial-a-2919", "state": "MERGED"},
      {"number": 71, "headRefName": "session/partial-b-2919", "state": "MERGED"}
    ]"#;

    // Fully measured: measured count equals the reclaimable count.
    let full = survey_with_index(
        &fx.repos_root,
        &nobody(),
        &|_: &Path| PrIndex::from_json(rows, 400),
        &no_agents,
        SurveyBudget::default(),
        false,
        &KeepList::default(),
        &[],
    );
    assert_eq!(full.reclaimable, 2);
    assert_eq!(
        full.reclaimable_measured, 2,
        "an unbounded survey must measure the whole reclaimable set"
    );

    // Starved: reclaimable still 2, measured drops — and the byte sum must not
    // be readable as the whole set's size.
    let starved = survey_with_index(
        &fx.repos_root,
        &nobody(),
        &|_: &Path| PrIndex::from_json(rows, 400),
        &no_agents,
        SurveyBudget {
            measure: Some(std::time::Duration::ZERO),
            classify: None,
        },
        false,
        &KeepList::default(),
        &[],
    );
    assert_eq!(starved.reclaimable, 2, "classification is unaffected");
    assert!(
        starved.reclaimable_measured < starved.reclaimable,
        "a starved measurement pass must report fewer measured than reclaimable"
    );
}

/// `remove_session_worktree` must REFUSE a git-locked worktree, not delete it
/// (#4732 — this test asserted the opposite until #4732 fixed the remover).
///
/// Why: `git worktree lock` is the only mechanism an operator has to say "leave
/// this alone", and git enforces it by exiting 128. The remover read every
/// non-zero exit as licence to run `std::fs::remove_dir_all` by hand, so
/// locking a worktree to protect it was precisely what got it deleted. That
/// behaviour was pinned HERE, by a #2919 test written to settle a different
/// question (what the return value means when the fallback succeeds) — which is
/// why the defect survived a round of review that read this file.
///
/// The return-value question that test was settling still matters, so it is
/// kept: a refusal must report NOT-removed, or the reclaim loop's
/// `outcome.removed() && !path.exists()` would count a surviving worktree as
/// reclaimed.
#[test]
fn remove_session_worktree_refuses_a_git_locked_worktree() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("locked-refusal-4732");
    land(&path);
    std::fs::write(path.join("precious.txt"), "operator work\n").expect("write precious file");
    fx.lock_worktree(&path);

    let outcome = crate::session_manager::decommission::remove_session_worktree(
        &path,
        "test",
        crate::session_manager::DirtyWorktreePolicy::Skip,
    );
    assert!(
        path.exists() && path.join("precious.txt").exists(),
        "a locked worktree must survive — git declined, and declining is a \
         refusal, not a failure to work around"
    );
    assert!(
        !outcome.removed(),
        "and the refusal must be reported as NOT removed: {outcome:?}"
    );
    assert!(
        outcome.reason().is_some(),
        "with a reason the caller can surface: {outcome:?}"
    );
}

#[test]
fn survey_separates_deadline_skips_from_lookup_failures() {
    // Both read as `BranchPrState::Unknown` but need opposite actions: one says
    // "raise the budget", the other says "check `gh`". Conflating them cost a
    // review round establishing that 169 unknowns against the real store were
    // unreachable repositories and detached HEADs rather than a second bug.
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("cause-split-2919");
    land(&path);

    // Deadline expired: counted as NOT INSPECTED, and as pr_state_unknown too.
    let skipped = survey_with_index(
        &fx.repos_root,
        &nobody(),
        &|_: &Path| merged_index("session/cause-split-2919", 80),
        &no_agents,
        SurveyBudget {
            measure: None,
            classify: Some(std::time::Instant::now() - std::time::Duration::from_secs(1)),
        },
        false,
        &KeepList::default(),
        &[],
    );
    assert!(
        skipped.not_inspected > 0,
        "the deadline skip must be counted"
    );
    assert_eq!(
        skipped.not_inspected, skipped.pr_state_unknown,
        "a deadline skip must not also read as a lookup failure"
    );

    // Inspected, but the index was TRUNCATED and never reached this branch: an
    // indeterminate answer, not a skip and not a failure.
    let unresolved = survey_with_index(
        &fx.repos_root,
        &nobody(),
        &|_: &Path| PrIndex::from_json(r#"[]"#, 0),
        &no_agents,
        SurveyBudget::default(),
        false,
        &KeepList::default(),
        &[],
    );
    assert_eq!(
        unresolved.not_inspected, 0,
        "nothing was skipped — the survey ran to completion"
    );
    assert!(
        unresolved.pr_state_unknown > 0,
        "but the lookup resolved nothing"
    );
    assert_eq!(
        unresolved.lookup_failed, 0,
        "a truncated index is not a broken one (#6561)"
    );
}

/// 🔴 #6561 REGRESSION: a FAILED lookup is counted apart from an indeterminate
/// one, and the survey keeps the reason.
///
/// Why: live on 2026-09-02 the route reported `pr_state_unknown: 261` of 261
/// surveyed, `reclaimable: 0`, and no cause — because `gh pr list` exited 4
/// (the daemon inherits neither `GH_TOKEN` nor `GH_CONFIG_DIR`) and every
/// failure was mapped to `Unknown`. On `origin/main` this test fails on
/// `lookup_failed`, which does not exist there.
#[test]
fn survey_counts_a_failed_lookup_apart_from_an_unknown_state() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("lookup-broke-6561");
    land(&path);

    let out = survey_with_index(
        &fx.repos_root,
        &nobody(),
        &|_: &Path| {
            PrIndex::unavailable_because(
                "`gh` exited 4: To get started with GitHub CLI, please run:  gh auth login"
                    .to_string(),
            )
        },
        &no_agents,
        SurveyBudget::default(),
        false,
        &KeepList::default(),
        &[],
    );
    assert!(out.lookup_failed > 0, "the failure must be counted");
    assert_eq!(
        out.pr_state_unknown, 0,
        "a broken lookup must not be filed as an indeterminate answer"
    );
    assert!(
        out.lookup_failure
            .as_deref()
            .is_some_and(|r| r.contains("gh auth login")),
        "the survey must keep `gh`'s own reason; got {:?}",
        out.lookup_failure
    );
    assert_eq!(
        out.reclaimable, 0,
        "a failed lookup still blocks (ADR-0045)"
    );
}

// ---------------------------------------------------------------------------
// The harness agent store, end to end (#6561)
// ---------------------------------------------------------------------------

/// Add a `.claude/worktrees/agent-<name>` worktree carrying an agent sentinel,
/// landed and pushed — the shape Claude Code's `isolation: "worktree"` leaves
/// behind when its agent has ended (#6561).
///
/// The harness lock is deliberately NOT applied: the harness releases it when
/// the agent ends, and that release is the evidence the sweep now reads.
fn released_agent_worktree(fx: &GitWorktreeFixture, name: &str) -> PathBuf {
    let path = fx.add_worktree_at(&fx.repo.join(".claude").join("worktrees"), name);
    land(&path);
    // #7771 (d): dispatched by a session `parent_ended_claims` proves ended.
    let owner = crate::session_manager::worktree_ownership::AgentWorktreeOwner {
        agent_id: name.to_string(),
        delegation_id: crate::core::agent::DelegationId::new(),
        parent_session_id: crate::core::session::SessionId(ENDED_PARENT),
    };
    crate::session_manager::worktree_ownership::write_agent_sentinel(&path, owner)
        .expect("write agent sentinel");
    path
}

/// The dispatching session every `released_agent_worktree` names (#7771).
const ENDED_PARENT: uuid::Uuid = uuid::Uuid::from_u128(0x7771_0000_0000_0000_0000_0000_0000_0001);

/// A claim snapshot whose owner map proves [`ENDED_PARENT`] ended (#7771).
fn parent_ended_claims() -> LiveClaims {
    LiveClaims {
        owners: crate::session_manager::worktree_reclaim_ownership::SessionOwners::observed([(
            ENDED_PARENT.to_string(),
            crate::session_manager::worktree_reclaim_claim::ClaimLiveness::SessionGone,
        )]),
        ..LiveClaims::default()
    }
}

/// A registry that has never heard of the agent — what every registry answers
/// after a daemon restart, and the answer that made the whole agent store
/// unreclaimable (#6561).
fn restarted_registry(_: &AgentWorktreeOwner) -> AgentDelegationState {
    AgentDelegationState::Unknown
}

/// The issue's acceptance, dry-run half: an `agent-*` worktree whose branch's
/// PR merged is LISTED as a reclaimable candidate (#6561).
///
/// Fails before #6561: the candidate is blocked at gate 4 with "the delegation
/// registry holds no record of that agent", `reclaimable` is 0, and the run
/// prints the reported `0 of 0 measured`.
#[test]
fn survey_offers_a_merged_agent_worktree_the_harness_released() {
    let fx = GitWorktreeFixture::new();
    let path = released_agent_worktree(&fx, "agent-6561e2e");
    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &no_keeps,
            agent_state: &restarted_registry,
            in_use_now: &|| Some(parent_ended_claims()),
            index_for: &|_: &Path| merged_index("wt/agent-6561e2e", 6561),
        },
        ReclaimMode::Report,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );
    let found = out
        .survey
        .candidates
        .iter()
        .find(|c| c.path == path)
        .unwrap_or_else(|| panic!("survey missed {}", path.display()));
    assert_eq!(found.verdict, ReclaimVerdict::Reclaimable { pr: 6561 });
    assert_eq!(out.survey.reclaimable, 1, "outcome: {out:?}");
    assert!(
        out.removed.is_empty() && path.exists(),
        "a dry run must delete nothing"
    );
}

/// The issue's acceptance, real-run half: the same worktree is RECLAIMED
/// (#6561).
///
/// Fails before #6561: `out.removed` is empty and the directory is still there.
#[test]
fn reclaim_reclaims_a_merged_agent_worktree_the_harness_released() {
    let fx = GitWorktreeFixture::new();
    let path = released_agent_worktree(&fx, "agent-6561reclaim");
    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &no_keeps,
            agent_state: &restarted_registry,
            in_use_now: &|| Some(parent_ended_claims()),
            index_for: &|_: &Path| merged_index("wt/agent-6561reclaim", 6562),
        },
        ReclaimMode::Remove,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );
    assert_eq!(out.removed, vec![path.clone()], "outcome: {out:?}");
    assert!(!path.exists(), "the directory must be gone");
    assert!(out.removal_failed.is_empty(), "outcome: {out:?}");
}

/// An agent worktree whose branch's PR is still OPEN is never a candidate
/// (#6561).
///
/// The permit above must not have widened past the landing-evidence gate: this
/// asserts the refusal is gate 5's, not the ownership gate's.
#[test]
fn reclaim_never_offers_an_agent_worktree_whose_pr_is_open() {
    let fx = GitWorktreeFixture::new();
    let path = released_agent_worktree(&fx, "agent-6561open");
    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &no_keeps,
            agent_state: &restarted_registry,
            in_use_now: &|| Some(parent_ended_claims()),
            index_for: &|_: &Path| open_index("wt/agent-6561open", 6563),
        },
        ReclaimMode::Remove,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );
    assert_eq!(out.survey.reclaimable, 0, "outcome: {out:?}");
    assert!(out.removed.is_empty() && path.exists());
    let found = out
        .survey
        .candidates
        .iter()
        .find(|c| c.path == path)
        .expect("listed");
    assert_eq!(
        found.verdict,
        ReclaimVerdict::blocked(ReclaimGate::PrState, "PR #6563 is still open"),
        "the refusal must be the landing-evidence gate's"
    );
}

/// An agent worktree holding uncommitted work is never a candidate, merged PR
/// or not (#6561). This assertion must never be relaxed.
#[test]
fn reclaim_never_offers_a_dirty_agent_worktree() {
    let fx = GitWorktreeFixture::new();
    let path = released_agent_worktree(&fx, "agent-6561dirty");
    std::fs::write(path.join("in-flight.rs"), "// unsaved\n").expect("write unsaved file");
    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &no_keeps,
            agent_state: &restarted_registry,
            in_use_now: &|| Some(parent_ended_claims()),
            index_for: &|_: &Path| merged_index("wt/agent-6561dirty", 6564),
        },
        ReclaimMode::Remove,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );
    assert_eq!(out.survey.reclaimable, 0, "outcome: {out:?}");
    assert!(out.removed.is_empty() && path.exists());
    let found = out
        .survey
        .candidates
        .iter()
        .find(|c| c.path == path)
        .expect("listed");
    assert!(
        matches!(&found.verdict, ReclaimVerdict::Blocked { reason, .. }
            if reason.contains("holds unsaved work")),
        "the refusal must be the unsaved-work gate's: {:?}",
        found.verdict
    );
}

/// A worktree the harness STILL holds is spared, and the operator is told
/// (#6561).
///
/// Fails before #6561: the harness lock read as an operator `git worktree lock`,
/// so the candidate was dropped at gate 1 as a plain `Blocked` and
/// `survey.agent_owned` came back empty — the silent `0 of 0` the issue reports.
#[test]
fn survey_discloses_a_harness_locked_agent_worktree() {
    let fx = GitWorktreeFixture::new();
    let path = released_agent_worktree(&fx, "agent-6561locked");
    fx.harness_lock_worktree(&path, "agent-6561locked");
    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &no_keeps,
            agent_state: &restarted_registry,
            in_use_now: &|| Some(nobody()),
            index_for: &|_: &Path| merged_index("wt/agent-6561locked", 6565),
        },
        ReclaimMode::Remove,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );
    assert!(out.removed.is_empty() && path.exists(), "outcome: {out:?}");
    let disclosed = out.survey.agent_owned.join("\n");
    assert_eq!(
        out.survey.agent_owned.len(),
        1,
        "the spared worktree must be reported exactly once: {disclosed}"
    );
    assert!(
        disclosed.contains("agent-6561locked"),
        "the disclosure must name the worktree: {disclosed}"
    );
}

// ---------------------------------------------------------------------------
// #7057 — one machine, two registered projects, two repositories
// ---------------------------------------------------------------------------

/// Run `git -C <dir> <args>`, panicking with git's own stderr on failure.
fn git_ok_7057(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("fixture: `git {}` could not be run: {e}", args.join(" ")));
    assert!(
        out.status.success(),
        "fixture: `git {}` failed in {}: {}",
        args.join(" "),
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A SECOND managed project under the same repos root, with one landed worktree.
///
/// Why: [`GitWorktreeFixture`] owns one project, and the bug this test exists
/// for needs two on one machine — the sweep enumerates every
/// `<repos_root>/<owner>/<repo>` it finds, so a second project is what makes
/// "which repository does this lookup belong to" a question with two answers.
/// What: a bare remote parked OUTSIDE the repos root (so it is not itself
/// enumerated as a project), a checkout at `<repos_root>/<owner>/<repo>` with
/// one pushed commit, and one worktree on a pushed branch. Returns
/// `(checkout, worktree)`.
fn second_project(repos_root: &Path, owner: &str, name: &str, branch: &str) -> (PathBuf, PathBuf) {
    let outside = repos_root
        .parent()
        .expect("repos root has a parent")
        .join(format!("{name}-remote.git"));
    let repo = repos_root.join(owner).join(name);
    std::fs::create_dir_all(&outside).expect("fixture: remote dir");
    std::fs::create_dir_all(&repo).expect("fixture: repo dir");
    git_ok_7057(&outside, &["init", "--bare", "--initial-branch=main"]);
    git_ok_7057(&repo, &["init", "--initial-branch=main"]);
    for (k, v) in [
        ("user.email", "ci@test.invalid"),
        ("user.name", "CI"),
        ("commit.gpgsign", "false"),
    ] {
        git_ok_7057(&repo, &["config", k, v]);
    }
    std::fs::write(repo.join("README.md"), "base\n").expect("fixture: README");
    git_ok_7057(&repo, &["add", "README.md"]);
    git_ok_7057(&repo, &["commit", "-m", "base"]);
    git_ok_7057(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            outside.to_str().expect("utf8 remote"),
        ],
    );
    git_ok_7057(&repo, &["push", "origin", "main"]);
    git_ok_7057(&repo, &["fetch", "origin"]);
    let wt = repo.join(".worktrees").join(name);
    git_ok_7057(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            branch,
            wt.to_str().expect("utf8 worktree path"),
        ],
    );
    for (k, v) in [
        ("user.email", "ci@test.invalid"),
        ("user.name", "CI"),
        ("commit.gpgsign", "false"),
    ] {
        git_ok_7057(&wt, &["config", k, v]);
    }
    land(&wt);
    (repo, wt)
}

/// Repoint a checkout's `origin` at `url` now that the local pushes are done.
///
/// The remote-tracking refs already exist locally, so nothing after this needs
/// to reach the (now fictional) remote — which is what lets the projects carry
/// real GitHub URLs while the test stays offline.
fn set_origin_7057(repo: &Path, url: &str) {
    git_ok_7057(repo, &["remote", "set-url", "origin", url]);
}

/// 🔴 #7057 regression: a prune sweep resolves EACH project's pull-request
/// lookups against that project's own `origin`.
///
/// Why: on 2026-09-07 a `tm session prune-worktrees --merged-prs` run for
/// `1m-consulting/adaptive-crm` resolved against `hotstats/hotstats-product-poc`
/// — a different registered project on the same machine — reclaimed nothing,
/// and reported "no pull request found" for branches whose pull requests had
/// merged. The two projects here reproduce that shape: same repos root, two
/// remotes, one sweep.
///
/// What: records the `--repo` slug the production argv builder produces for each
/// registry root the sweep visits, asserts each root got its OWN repository, and
/// asserts the worktree whose branch is merged in the SECOND project is the one
/// reported reclaimable. Fails on `origin/main`, where no lookup names a
/// repository at all and the slug map is empty.
#[test]
fn prune_resolves_each_projects_repo_from_its_own_origin_7057() {
    use crate::core::gh_identity::GhEnv;
    use crate::session_manager::worktree_reclaim_gh::gh_pr_list_command;
    use crate::session_manager::worktree_repo_slug::repo_slug_for;

    const A_URL: &str = "https://github.com/1m-consulting/adaptive-crm.git";
    const A_SLUG: &str = "1m-consulting/adaptive-crm";
    const B_URL: &str = "git@github.com:hotstats/hotstats-product-poc.git";
    const B_SLUG: &str = "hotstats/hotstats-product-poc";
    const B_BRANCH: &str = "feat/demo-seed-fixtures";

    let fx = GitWorktreeFixture::new();
    let a_wt = fx.add_worktree("adaptive-7057");
    land(&a_wt);
    // #7771 (f): unpublished work, so only a merged PR could vouch for it.
    GitWorktreeFixture::commit_unpushed(&a_wt);
    let (b_repo, b_wt) =
        second_project(&fx.repos_root, "hotstats", "hotstats-product-poc", B_BRANCH);
    set_origin_7057(&fx.repo, A_URL);
    set_origin_7057(&b_repo, B_URL);

    // What the production argv builder was handed, per registry root.
    let seen: RefCell<Vec<(PathBuf, String)>> = RefCell::new(Vec::new());
    let index_for = |root: &Path| -> PrIndex {
        let slug = repo_slug_for(root).expect("each project's origin resolves");
        let cmd = gh_pr_list_command(root, &GhEnv::default(), &slug);
        let argv: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let at = argv
            .iter()
            .position(|a| a == "--repo")
            .expect("every pull-request lookup names its repository (#7057)");
        let named = argv[at + 1].clone();
        seen.borrow_mut().push((root.to_path_buf(), named.clone()));
        // Only the SECOND project has the merged pull request. A lookup that
        // leaked into the wrong repository would hand this branch to the wrong
        // root and the reclaimable set below would be wrong too.
        if named == B_SLUG {
            merged_index(B_BRANCH, 61)
        } else {
            PrIndex::from_json("[]", 400)
        }
    };

    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &no_keeps,
            agent_state: &no_agents,
            in_use_now: &|| Some(nobody()),
            index_for: &index_for,
        },
        ReclaimMode::Report,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );

    let seen = seen.into_inner();
    let slug_for = |root: &Path| -> Option<String> {
        seen.iter().find(|(r, _)| r == root).map(|(_, s)| s.clone())
    };
    let a_root = std::fs::canonicalize(&fx.repo).expect("canonical a");
    let b_root = std::fs::canonicalize(&b_repo).expect("canonical b");
    assert_eq!(
        slug_for(&a_root).as_deref(),
        Some(A_SLUG),
        "project A's lookup must name its own repository; saw {seen:?}"
    );
    assert_eq!(
        slug_for(&b_root).as_deref(),
        Some(B_SLUG),
        "project B's lookup must name its own repository; saw {seen:?}"
    );

    let reclaimable: Vec<&PathBuf> = out
        .survey
        .candidates
        .iter()
        .filter(|c| c.verdict.is_reclaimable())
        .map(|c| &c.path)
        .collect();
    assert_eq!(
        reclaimable,
        vec![&b_wt],
        "only the worktree whose branch merged in {B_SLUG} is reclaimable; outcome: {out:?}"
    );
    assert!(
        !reclaimable.contains(&&a_wt),
        "project A's worktree has no merged pull request in its own repository"
    );
}

/// 🔴 REGRESSION (#8109): every surveyed worktree gets exactly ONE decision
/// line naming its path and its verdict — a grant as much as a refusal.
///
/// Why: a no-PR worktree was reclaimed on 2026-09-16 with no reason logged,
/// while its blocked siblings' entries carried one. Fails on origin/main
/// `6e3203299`, where the sweep logs nothing per surveyed candidate.
#[test]
fn worktree_8109_every_surveyed_worktree_gets_one_decision_line() {
    use tracing_subscriber::layer::SubscriberExt;

    let fx = GitWorktreeFixture::new();
    let granted = fx.add_worktree("decide-8109-merged");
    let refused = fx.add_worktree("decide-8109-nopr");
    land(&granted);
    // No pull request AND a commit no `origin` ref carries, so neither route to
    // landing evidence admits it.
    GitWorktreeFixture::commit_unpushed(&refused);
    crate::test_support::enable_event_capture();
    let buffer = trusty_common::log_buffer::LogBuffer::new(256);
    let subscriber = tracing_subscriber::registry().with(
        trusty_common::log_buffer::LogBufferLayer::new(buffer.clone()),
    );
    let out = tracing::subscriber::with_default(subscriber, || {
        reclaim_scoped(
            &fx.repos_root,
            &FreshProbes {
                prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
                launched_from: &[],
                cwd_holder: &|_| None,
                keep_list: &no_keeps,
                agent_state: &no_agents,
                in_use_now: &|| Some(nobody()),
                index_for: &|_: &Path| merged_index("session/decide-8109-merged", 41),
            },
            ReclaimMode::Report,
            &[],
            &crate::session_manager::worktree_scope::WorktreeScope::all(),
        )
    });
    let lines = buffer.tail(256);
    // The main checkout is surveyed (and refused at gate 1) too, so every
    // candidate is checked, and the two worktrees are then named explicitly.
    for candidate in &out.survey.candidates {
        // The exact field, not a substring: the main checkout's path is a
        // prefix of every worktree path beneath it.
        let field = format!(" path={} branch=", candidate.path.display());
        let matching: Vec<&String> = lines
            .iter()
            .filter(|l| l.contains("(#8109)") && l.contains(&field))
            .collect();
        assert_eq!(matching.len(), 1, "one line for {field}: {lines:#?}");
        let decision = candidate.verdict.decision();
        assert!(matching[0].contains(&decision), "{decision}: {matching:?}");
    }
    let decision_of = |name: &str| {
        out.survey
            .candidates
            .iter()
            .find(|c| c.path.ends_with(name))
            .map(|c| c.verdict.decision())
            .unwrap_or_else(|| panic!("{name} surveyed: {:?}", out.survey.candidates))
    };
    assert_eq!(
        decision_of("decide-8109-merged"),
        "reclaimable — landing evidence is PR #41"
    );
    let refusal = decision_of("decide-8109-nopr");
    assert!(refusal.starts_with("refused at gate"), "{refusal}");
    assert!(
        granted.exists() && refused.exists(),
        "Report mode removes nothing"
    );
}

/// Criterion 1 (#12224): the cleanup never removes a merged, clean worktree that
/// a live managed session uses as its project root.
///
/// Why this shape: it is `reclaim_remove_mode_reclaims_a_clean_merged_worktree`
/// (which deletes the tree) with one change — a live session record whose
/// `workspace_path` is the tree, the `.worktrees/ta` incident of 2026-11-29.
#[test]
fn reclaim_spares_a_merged_clean_worktree_that_is_a_live_sessions_root_12224() {
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("live-root-12224");
    land(&path);
    let session_root = || {
        Some(LiveClaims::foreign(vec![WorkspaceClaim::with_liveness(
            "6dd1dcd3-1e25-4e1c-9ba0-8fe379e420a7",
            &path,
            ClaimLiveness::Live,
        )]))
    };
    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &no_keeps,
            agent_state: &no_agents,
            in_use_now: &session_root,
            index_for: &|_: &Path| merged_index("session/live-root-12224", 12224),
        },
        ReclaimMode::Remove,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );
    assert!(
        path.exists(),
        "the sweep deleted a live session's root: {out:?}"
    );
    assert!(out.removed.is_empty(), "outcome: {out:?}");
    assert!(
        format!("{out:?}").contains("6dd1dcd3-1e25-4e1c-9ba0-8fe379e420a7"),
        "the refusal names the session: {out:?}"
    );
}

/// Criterion 2 (#12224): the cleanup never removes a merged, clean worktree that
/// a live tmux pane stands in, and the refusal names the pane's session.
///
/// Why this shape: the same deletable fixture, with nothing registered at all —
/// only a real pane on a private tmux server, read through the production pane
/// probe the reclaim entry point composes into its cwd gate.
#[test]
fn reclaim_spares_a_merged_clean_worktree_a_live_tmux_pane_stands_in_12224() {
    use crate::session_manager::live_roots::{pane_roots_of, removal_refusal};
    use crate::test_support::tmux_session::{
        PrivateTmuxServer, ScratchTmuxSession, reserved_session_name,
    };
    if !ScratchTmuxSession::tmux_available("tmux") {
        eprintln!("tmux is not installed; there is no pane to stand in the tree");
        return;
    }
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("live-pane-12224");
    land(&path);
    let server = PrivateTmuxServer::new("tmux", "reclaim-pane-12224");
    let name = reserved_session_name("reclaim-pane-12224");
    let _pane = ScratchTmuxSession::spawn_in_on_socket(
        "tmux",
        Some(server.name()),
        &name,
        Some(&path),
        "sleep 600",
    );
    let socket_dir = crate::core::tmux_server::ambient_socket_dir();
    let servers = [server.name().to_owned()];
    let pane_holder = |p: &Path| removal_refusal(p, &pane_roots_of(&socket_dir, &servers));

    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &pane_holder,
            keep_list: &no_keeps,
            agent_state: &no_agents,
            in_use_now: &|| Some(nobody()),
            index_for: &|_: &Path| merged_index("session/live-pane-12224", 12224),
        },
        ReclaimMode::Remove,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );
    assert!(
        path.exists(),
        "the sweep deleted a live pane's cwd: {out:?}"
    );
    assert!(out.removed.is_empty(), "outcome: {out:?}");
    assert!(
        format!("{:?}", out.refused_at_recheck).contains(&name),
        "the refusal names the pane's session: {out:?}"
    );
}

/// The tmux name the #12224 adopted-pane test registers on its fake driver.
const ADOPTED_12224: &str = "tm-adopted-cwd-12224";

/// Why: #12224 residual gap. `adopt_existing` stores an `Active` record whose
/// `cwd` is the pane's project root and whose `workspace_path` is `None`, and
/// `workspace_claims` drops every record with no `workspace_path`, so neither
/// gate 2 nor the last-moment guard sees the session.
/// What: adopts a pane whose `cwd` is a merged, clean worktree, builds the
/// claim set through the real `SessionManager::workspace_claims`, and runs a
/// Remove-mode reclaim with no process and no pane inside the tree. The tree
/// must survive, and the outcome must name the adopted session.
/// Test: this function IS the test; red-first, expected to fail on main.
#[test]
fn reclaim_spares_a_live_records_cwd_12224() {
    // #12224: the record shape `adopt_existing` builds (adopt.rs:308/313).
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build a test runtime");
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree("live-cwd-12224");
    land(&path);
    let store_dir = tempfile::TempDir::new().expect("store tempdir");
    let (record, claims) = rt.block_on(async {
        let (mgr, fake) = crate::session_manager::tests::make_manager(&store_dir).await;
        // The pane is live: the probe lists it, so its record reads Live.
        fake.seeded_names.lock().unwrap().push(ADOPTED_12224.into());
        let record = mgr
            .adopt_existing(
                ADOPTED_12224,
                path.clone(),
                "adopted pane whose root is a worktree".into(),
                crate::runtime::RuntimeKind::default(),
                false,
            )
            .await
            .expect("adopt the live pane");
        (record, mgr.workspace_claims(None).await)
    });
    assert_eq!(
        record.state,
        crate::session_manager::record::ManagedSessionState::Active
    );
    assert_eq!(record.cwd, path, "the adopted record's cwd is the tree");
    assert!(
        record.workspace_path.is_none(),
        "the adopt shape carries no workspace_path: {record:?}"
    );

    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &no_keeps,
            agent_state: &no_agents,
            in_use_now: &|| Some(claims.clone()),
            index_for: &|_: &Path| merged_index("session/live-cwd-12224", 12224),
        },
        ReclaimMode::Remove,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );
    assert!(
        path.exists(),
        "the sweep deleted a live adopted session's cwd (#12224): {out:?}"
    );
    assert!(out.removed.is_empty(), "outcome: {out:?}");
    assert!(
        format!("{out:?}").contains(&record.id.to_string()),
        "the refusal names the adopted session {}: {out:?}",
        record.id
    );
}

/// How a #12224 fail-closed reclaim test leaves the store after its adopt.
#[derive(Debug, Clone, Copy)]
enum Damage12224 {
    /// The record's state is unknown, so `sessions.json` no longer loads.
    UnknownState,
    /// `sessions.json` is not JSON at all.
    Garbage,
    /// The record's cwd is a relative path.
    RelativeCwd,
    /// The record reads `stopped` and its cwd is the tree.
    Stopped,
}

/// Leave the store as `damage` says; `record` was adopted with its cwd
/// outside `tree`, so only the damage can protect the tree (#12224).
async fn damage_store_12224(
    mgr: &crate::session_manager::SessionManager,
    store_dir: &Path,
    record: &crate::session_manager::record::SessionRecord,
    tree: &Path,
    damage: Damage12224,
) {
    let store = store_dir.join("sessions.json");
    let mut changed = record.clone();
    match damage {
        Damage12224::UnknownState => {
            let mut value = serde_json::to_value(record).expect("record as json");
            value["state"] = serde_json::json!("zombie-12224");
            value["cwd"] = serde_json::json!(tree);
            let mut sessions = serde_json::Map::new();
            sessions.insert(record.id.to_string(), value);
            let doc = serde_json::json!({ "sessions": sessions });
            std::fs::write(&store, doc.to_string()).expect("write the store");
            return;
        }
        Damage12224::Garbage => {
            std::fs::write(&store, b"{ not json ]").expect("write the store");
            return;
        }
        Damage12224::RelativeCwd => changed.cwd = PathBuf::from("relative/cwd-12224"),
        Damage12224::Stopped => {
            changed.state = crate::session_manager::record::ManagedSessionState::Stopped;
            changed.cwd = tree.to_path_buf();
        }
    }
    mgr.store
        .write()
        .await
        .upsert(changed)
        .await
        .expect("upsert the changed record");
}

/// Why: #12224 fail-closed arms, reclaim side — every one must keep the tree.
/// What: adopts a live pane whose cwd is elsewhere, applies `damage`, builds
/// the claims through the real `workspace_claims`, and runs a Remove-mode
/// reclaim over one merged, clean tree with no process or pane inside it.
/// Asserts the tree survives and the outcome carries `reason`, or the adopted
/// session's id when `reason` is `None`.
fn assert_reclaim_keeps_12224(name: &str, damage: Damage12224, reason: Option<&str>) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build a test runtime");
    let fx = GitWorktreeFixture::new();
    let path = fx.add_worktree(name);
    land(&path);
    let store_dir = tempfile::TempDir::new().expect("store tempdir");
    let elsewhere = tempfile::TempDir::new().expect("elsewhere tempdir");
    let tmux_name = format!("tm-{name}");
    let (record, claims) = rt.block_on(async {
        let (mgr, fake) = crate::session_manager::tests::make_manager(&store_dir).await;
        fake.seeded_names.lock().unwrap().push(tmux_name.clone());
        let record = mgr
            .adopt_existing(
                &tmux_name,
                elsewhere.path().to_path_buf(),
                "adopted pane standing elsewhere".into(),
                crate::runtime::RuntimeKind::default(),
                false,
            )
            .await
            .expect("adopt the live pane");
        damage_store_12224(&mgr, store_dir.path(), &record, &path, damage).await;
        let claims = mgr.workspace_claims(None).await;
        (record, claims)
    });
    let branch = format!("session/{name}");
    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &no_keeps,
            agent_state: &no_agents,
            in_use_now: &|| Some(claims.clone()),
            index_for: &|_: &Path| merged_index(&branch, 12224),
        },
        ReclaimMode::Remove,
        &[],
        &crate::session_manager::worktree_scope::WorktreeScope::all(),
    );
    assert!(
        path.exists(),
        "{damage:?} let the reclaim delete the tree (#12224): {out:?}"
    );
    assert!(out.removed.is_empty(), "{damage:?}: {out:?}");
    let expected = reason.map_or_else(|| record.id.to_string(), str::to_string);
    assert!(
        format!("{out:?}").contains(&expected),
        "{damage:?}: the keep names `{expected}`: {out:?}"
    );
}

/// Why: #12224 fail-closed arm — a record of unknown state stops the store
/// loading, and `list` then serves a cached set that can miss a live session.
/// Test: this function IS the test; on 923dd0f960 the tree is removed.
#[test]
fn reclaim_keeps_every_tree_when_the_store_is_unreadable_12224() {
    assert_reclaim_keeps_12224(
        "unreadable-store-12224",
        Damage12224::UnknownState,
        Some("session store could not be read"),
    );
}

/// Why: #12224 fail-closed arm — a store file that is not JSON at all.
/// Test: this function IS the test; on 923dd0f960 the tree is removed.
#[test]
fn reclaim_keeps_every_tree_when_the_store_is_garbage_12224() {
    assert_reclaim_keeps_12224(
        "garbage-store-12224",
        Damage12224::Garbage,
        Some("session store could not be read"),
    );
}

/// Why: #12224 fail-closed arm — a live record whose cwd is relative cannot
/// be placed, so no tree can be shown free of it.
/// Test: this function IS the test; on 923dd0f960 the tree is removed.
#[test]
fn reclaim_keeps_every_tree_for_a_relative_live_cwd_12224() {
    assert_reclaim_keeps_12224(
        "relative-cwd-12224",
        Damage12224::RelativeCwd,
        Some("has no absolute cwd"),
    );
}

/// Why: #12224 critic — state is not liveness (#4288). A pane tmux still
/// lists, whose record drifted to `stopped`, keeps the tree it stands in.
/// Test: this function IS the test; on 923dd0f960 the tree is removed.
#[test]
fn reclaim_spares_a_stopped_records_cwd_12224() {
    assert_reclaim_keeps_12224("stopped-cwd-12224", Damage12224::Stopped, None);
}
