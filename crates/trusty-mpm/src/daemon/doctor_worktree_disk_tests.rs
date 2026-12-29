//! Tests for the `worktree_disk` doctor probe (#2919).
//!
//! Why: the probe's value is entirely in WHICH verdict it picks — an operator
//! who sees `Ok` next to a terabyte learns nothing, and one who sees `Unknown`
//! every run stops reading the report. Those branches are pinned here against
//! hand-built surveys so no repos root, `gh`, or terabyte of fixtures is
//! needed.
//! What: the pure `build_worktree_disk_check` verdicts, the byte formatter, and
//! the two "nothing to survey" short-circuits in `check_worktree_disk`.

use std::path::PathBuf;

use tempfile::TempDir;

use super::*;
use crate::session_manager::record::{ManagedSessionId, ManagedSessionState};
use crate::session_manager::tests::FakeTmuxDriver;
use crate::session_manager::worktree_git_fixture::GitWorktreeFixture;
use crate::session_manager::worktree_reclaim::{
    BranchPrState, ReclaimCandidate, ReclaimGate, ReclaimVerdict,
};
use crate::session_manager::worktree_reclaim_sweep::survey_with_index;
use crate::session_manager::{SessionManager, tests::make_active_test_record};

/// Build a survey holding `candidates`, with the totals derived the same way
/// the real survey derives them.
fn survey_of(candidates: Vec<ReclaimCandidate>) -> ReclaimSurvey {
    let mut s = ReclaimSurvey::default();
    for c in &candidates {
        match c.bytes {
            Some(b) => {
                s.total_bytes += b;
                if matches!(c.verdict, ReclaimVerdict::Reclaimable { .. }) {
                    s.reclaimable_bytes += b;
                }
            }
            None => s.unmeasured += 1,
        }
        if matches!(c.verdict, ReclaimVerdict::Reclaimable { .. }) {
            s.reclaimable += 1;
        } else {
            s.blocked += 1;
        }
        if c.pr == BranchPrState::Unknown {
            s.pr_state_unknown += 1;
        }
    }
    s.candidates = candidates;
    s
}

fn candidate(bytes: Option<u64>, pr: BranchPrState, verdict: ReclaimVerdict) -> ReclaimCandidate {
    ReclaimCandidate {
        path: PathBuf::from("/tmp/wt"),
        branch: Some("feat/x".into()),
        registry_root: PathBuf::from("/tmp"),
        bytes,
        pr,
        verdict,
    }
}

#[test]
fn worktree_disk_check_is_ok_with_no_worktrees() {
    let check = build_worktree_disk_check(&survey_of(vec![]));
    assert_eq!(check.status, CheckStatus::Ok);
    assert_eq!(check.name, "worktree_disk");
}

#[test]
fn worktree_disk_check_warns_when_bytes_are_reclaimable() {
    // Two worktrees, one reclaimable: the operator must see BOTH the total and
    // the reclaimable share, plus the command that acts on it.
    let s = survey_of(vec![
        candidate(
            Some(4 * 1024 * 1024 * 1024),
            BranchPrState::Merged { pr: 7 },
            ReclaimVerdict::Reclaimable { pr: 7 },
        ),
        candidate(
            Some(2 * 1024 * 1024 * 1024),
            BranchPrState::Open { pr: 9 },
            ReclaimVerdict::Blocked {
                gate: ReclaimGate::PrState,
                reason: "PR #9 is still open".into(),
            },
        ),
    ]);
    let check = build_worktree_disk_check(&s);
    assert_eq!(check.status, CheckStatus::Warn);
    assert!(check.message.contains("6.0 GiB"), "{}", check.message);
    assert!(check.message.contains("4.0 GiB"), "{}", check.message);
    assert!(
        check.message.contains("prune-worktrees --merged-prs"),
        "must name the remediation command: {}",
        check.message
    );
}

#[test]
fn worktree_disk_check_is_unknown_when_no_pr_state_resolved() {
    // A survey that resolved nothing has NOT established the workspace is
    // healthy. Reporting Ok here would be the fail-open shape #2919 is about:
    // a `gh` that is missing or unauthenticated would make every worktree
    // unclassifiable and the probe would read green forever.
    let s = survey_of(vec![
        candidate(
            Some(1024),
            BranchPrState::Unknown,
            ReclaimVerdict::Blocked {
                gate: ReclaimGate::PrState,
                reason: "unknown".into(),
            },
        ),
        candidate(
            Some(2048),
            BranchPrState::Unknown,
            ReclaimVerdict::Blocked {
                gate: ReclaimGate::PrState,
                reason: "unknown".into(),
            },
        ),
    ]);
    let check = build_worktree_disk_check(&s);
    assert_eq!(check.status, CheckStatus::Unknown);
    assert_ne!(check.status, CheckStatus::Ok);
    assert!(check.message.contains("gh"), "{}", check.message);
}

/// 🔴 #6867: a SUSPENDED poll reaches the operator through the same clause a
/// broken one does, naming the strike count and when polling resumes.
///
/// Why: the closure condition asks for the backoff to be "surfaced in
/// `tm doctor`". It is surfaced by riding the `lookup_failure` channel #6561
/// already built rather than by adding a second one — this test is what pins
/// that the reason survives the trip verbatim instead of being summarised
/// away.
#[test]
fn worktree_disk_check_reports_a_suspended_gh_poll() {
    let suspended =
        "gh polling suspended: 3 consecutive timeouts, next retry at 14:32:10 EDT".to_string();
    let mut s = survey_of(vec![candidate(
        Some(4096),
        BranchPrState::LookupFailed {
            reason: suspended.clone(),
        },
        ReclaimVerdict::Blocked {
            gate: ReclaimGate::PrState,
            reason: suspended.clone(),
        },
    )]);
    s.lookup_failed = 1;
    s.lookup_failure = Some(suspended.clone());

    let check = build_worktree_disk_check(&s);
    assert!(check.message.contains(&suspended), "{}", check.message);
    assert_ne!(
        check.status,
        CheckStatus::Ok,
        "a survey that could not poll at all must not read healthy"
    );
}

#[test]
fn worktree_disk_check_is_ok_when_nothing_is_reclaimable() {
    // Some PR state DID resolve, and nothing is reclaimable: healthy, but the
    // number is still reported.
    let s = survey_of(vec![candidate(
        Some(3 * 1024 * 1024),
        BranchPrState::Open { pr: 3 },
        ReclaimVerdict::Blocked {
            gate: ReclaimGate::PrState,
            reason: "PR #3 is still open".into(),
        },
    )]);
    let check = build_worktree_disk_check(&s);
    assert_eq!(check.status, CheckStatus::Ok);
    assert!(check.message.contains("3.0 MiB"), "{}", check.message);
}

#[test]
fn worktree_disk_check_is_unknown_when_the_walk_is_incomplete() {
    // #2919 HIGH: a 3-second budget against a >600s walk means the figure is a
    // floor. Reporting `Ok` from it inverts the check — the fuller the disk,
    // the less gets measured, and the more confidently it would read healthy.
    let s = survey_of(vec![
        candidate(
            Some(1024),
            BranchPrState::Open { pr: 1 },
            ReclaimVerdict::Blocked {
                gate: ReclaimGate::PrState,
                reason: "open".into(),
            },
        ),
        candidate(
            None,
            BranchPrState::Open { pr: 2 },
            ReclaimVerdict::Blocked {
                gate: ReclaimGate::PrState,
                reason: "open".into(),
            },
        ),
    ]);
    let check = build_worktree_disk_check(&s);
    assert_ne!(
        check.status,
        CheckStatus::Ok,
        "a partial walk must never read healthy: {}",
        check.message
    );
    assert_eq!(check.status, CheckStatus::Unknown);
    assert!(check.message.contains("UNDETERMINED"), "{}", check.message);
}

#[test]
fn worktree_disk_check_flags_an_undercounted_total() {
    // A total assembled from partly-unmeasurable worktrees must say so —
    // reporting it bare would be the "cleanup reported as done when it had not
    // happened" failure the post-mortem's constraint 8 names.
    let s = survey_of(vec![
        candidate(
            Some(1024),
            BranchPrState::Open { pr: 1 },
            ReclaimVerdict::Blocked {
                gate: ReclaimGate::PrState,
                reason: "open".into(),
            },
        ),
        candidate(
            None,
            BranchPrState::Open { pr: 2 },
            ReclaimVerdict::Blocked {
                gate: ReclaimGate::PrState,
                reason: "open".into(),
            },
        ),
    ]);
    let check = build_worktree_disk_check(&s);
    assert!(
        check.message.contains("UNDERCOUNT"),
        "an unmeasured worktree must be disclosed: {}",
        check.message
    );
}

/// A budget-expired probe never prints its partial sum in the total's position.
///
/// Why (#7886): the owner's run read "41.8 MiB across 212 worktree(s) — 210
/// unmeasured …" for a 146 GB store. The disclosure was present and the
/// headline still SAID 41.8 MiB was what 212 worktrees hold, which is the
/// downgraded-failure shape: a budget expiry rendered as a successful
/// measurement. This asserts the exact string the pre-#7886 code emitted is
/// absent, so it fails against that code and cannot pass by accident.
#[test]
fn worktree_disk_check_never_prints_a_partial_sum_as_a_total() {
    let blocked = || ReclaimVerdict::Blocked {
        gate: ReclaimGate::PrState,
        reason: "open".into(),
    };
    let s = survey_of(vec![
        candidate(Some(43_834_572), BranchPrState::Open { pr: 1 }, blocked()),
        candidate(None, BranchPrState::Open { pr: 2 }, blocked()),
        candidate(None, BranchPrState::Open { pr: 3 }, blocked()),
    ]);
    let check = build_worktree_disk_check(&s);
    let as_a_total = format!(
        "{} across {} worktree(s)",
        crate::disk::human_bytes(s.total_bytes),
        s.candidates.len()
    );
    assert!(
        !check.message.contains(&as_a_total),
        "the partial sum was presented as the total ({as_a_total}): {}",
        check.message
    );
    assert!(
        check.message.contains("UNKNOWN") && check.message.contains("at least"),
        "a partial probe must mark its figure a floor: {}",
        check.message
    );
    // And the count beside the figure is what was MEASURED, not the fleet size.
    assert!(
        check.message.contains("across 1 of 3 worktree(s)"),
        "the coverage the figure covers must be named: {}",
        check.message
    );
    assert_ne!(check.status, CheckStatus::Ok, "{}", check.message);
}

#[tokio::test]
async fn worktree_disk_check_is_ok_without_a_repos_root() {
    let check = check_worktree_disk(None, &LiveClaims::default()).await;
    assert_eq!(check.status, CheckStatus::Ok);
    assert_eq!(check.name, "worktree_disk");
}

#[tokio::test]
async fn worktree_disk_check_is_ok_for_a_missing_repos_root() {
    let missing = PathBuf::from("/nonexistent-repos-root-2919");
    let check = check_worktree_disk(Some(&missing), &LiveClaims::default()).await;
    assert_eq!(check.status, CheckStatus::Ok);
}

// ---------------------------------------------------------------------------
// #7259 — the claim set the probe surveys with
// ---------------------------------------------------------------------------

/// The adopted pane from the #7232 incident: a `deleted` record holding an
/// ORG-level `workspace_path`, one level above every repository under it.
///
/// Why: the record's `state` must never be what decides anything (#2919
/// measured a live session in a terminal-looking record), so the fixture is
/// deliberately terminal — an assertion that passed by reading `state` would
/// pass here for the wrong reason.
/// What: seeds one record under `tmux_name` into a manager backed by
/// `FakeTmuxDriver`, so the test controls exactly which names a
/// `tmux list-sessions` reports.
async fn manager_claiming(
    dir: &TempDir,
    fake: std::sync::Arc<FakeTmuxDriver>,
    tmux_name: &str,
    org_path: &Path,
) -> SessionManager {
    let mgr = SessionManager::new(dir.path(), fake)
        .await
        .expect("manager");
    let mut record = make_active_test_record(
        tmux_name,
        "adopted pane",
        org_path.to_str().expect("utf8 org path"),
    );
    record.id = ManagedSessionId::for_adopted_tmux_name(tmux_name);
    record.state = ManagedSessionState::Deleted;
    mgr.store
        .write()
        .await
        .upsert(record)
        .await
        .expect("upsert");
    mgr
}

/// Put a worktree in the state a merged pull request leaves behind: one
/// commit, pushed. `commit_all_and_push` runs a real `git commit`, which
/// refuses an empty one, so the file write is required rather than incidental.
fn land(path: &Path) {
    std::fs::write(path.join("landed.rs"), "// landed\n").expect("write landed file");
    GitWorktreeFixture::commit_all_and_push(path, "landed");
}

/// A pull-request index naming one branch as merged.
fn merged_index(branch: &str, pr: u64) -> PrIndex {
    PrIndex::from_json(
        &format!(r#"[{{"number": {pr}, "headRefName": "{branch}", "state": "MERGED"}}]"#),
        400,
    )
}

/// 🔴 #7259, the reported defect: a tombstoned adopted session claiming an
/// ORG-level path must not hide the orphaned disk beneath it.
///
/// Why: `run_doctor_for_manager` built this probe's claim set from
/// `mgr.list()`, which has no liveness in it — so one `deleted` record for the
/// pane `tm-bobmatnyc`, holding `<repos_root>/<owner>`, covered every worktree
/// in every repository below it and the disk figures counted the whole subtree
/// as in use. On `65d31525b` this worktree comes back blocked at gate 2 and the
/// check reports nothing reclaimable.
/// What: one real merged, clean, pushed worktree under an org-level path that
/// only a dead session claims; tmux answers, and does not list that name.
#[tokio::test]
async fn a_dead_sessions_org_level_claim_no_longer_hides_orphaned_disk() {
    let fx = GitWorktreeFixture::new();
    let wt = fx.add_worktree("doctor-7259");
    land(&wt);
    let org = fx.repo.parent().expect("owner dir above the checkout");

    let dir = TempDir::new().expect("tempdir");
    // Seeded with a DIFFERENT live name: the probe answered, and `tm-bobmatnyc`
    // was not in the answer.
    let fake = FakeTmuxDriver::new();
    fake.seeded_names
        .lock()
        .unwrap()
        .push("tm-someone-else".into());
    let mgr = manager_claiming(&dir, fake, "tm-bobmatnyc", org).await;

    let check = check_worktree_disk_with_index(
        ROW_BUDGET,
        Some(&fx.repos_root),
        &mgr.workspace_claims(None).await,
        |_: &Path| merged_index("session/doctor-7259", 7259),
        &[],
    )
    .await;

    assert_eq!(
        check.status,
        CheckStatus::Warn,
        "a merged worktree claimed only by a dead session is reclaimable disk: {}",
        check.message
    );
    assert!(
        check.message.contains("prune-worktrees --merged-prs"),
        "the reclaim command must be advertised: {}",
        check.message
    );
}

/// 🔴 #5856 / #7232's fail direction, restated at this probe: an unobservable
/// tmux is not an empty tmux, so the same claim still hides the same worktree.
///
/// Why: the probe reports a number an operator acts on with a DELETE, so a
/// liveness question nobody could answer must resolve toward "in use". This is
/// the assertion that stops the fix above from being implemented as "ignore
/// tombstones", which would discard live sessions' claims during a tmux outage.
///
/// #7652: the claim is on THE WORKTREE, where a foreign claim can still veto. At
/// the org-level path the sibling above uses, the #7652 narrowing decides the
/// candidate before liveness is consulted at all — a project-level claim is
/// evidence about the project, not about a worktree nested under it — so the
/// liveness question this test is about has to be asked at a path where the
/// answer can still matter.
#[tokio::test]
async fn an_unobservable_tmux_still_hides_the_same_worktree() {
    let fx = GitWorktreeFixture::new();
    let wt = fx.add_worktree("doctor-7259-failclosed");
    land(&wt);

    let dir = TempDir::new().expect("tempdir");
    let fake = FakeTmuxDriver::new();
    let mgr = manager_claiming(&dir, fake.clone(), "tm-bobmatnyc", &wt).await;
    *fake.list_sessions_should_fail.lock().unwrap() = true;

    let check = check_worktree_disk_with_index(
        ROW_BUDGET,
        Some(&fx.repos_root),
        &mgr.workspace_claims(None).await,
        |_: &Path| merged_index("session/doctor-7259-failclosed", 7259),
        &[],
    )
    .await;

    assert_ne!(
        check.status,
        CheckStatus::Warn,
        "a probe that could not read tmux must keep the claim, not reclaim under it: {}",
        check.message
    );
    assert!(
        !check.message.contains("prune-worktrees --merged-prs"),
        "nothing may be advertised as reclaimable here: {}",
        check.message
    );
}

#[test]
fn worktree_disk_timeout_is_a_bounded_constant() {
    // The worst case — budget plus grace — must clear the client's 10-second
    // `DEFAULT_REQUEST_TIMEOUT`, or this probe breaks the very `/api/v1/doctor`
    // response it reports in. A 30-second budget did exactly that, failing
    // `execute_doctor_against_test_daemon` with "daemon unreachable".
    assert!(SURVEY_TIMEOUT.as_secs() > 0, "the probe must do some work");
    // Two phases now — classify, then measure — each bounded by SURVEY_TIMEOUT,
    // plus the subprocess grace. That is the real ceiling the client must clear.
    let worst_case = SURVEY_TIMEOUT + SURVEY_TIMEOUT + SURVEY_TIMEOUT_GRACE;
    assert!(
        worst_case < std::time::Duration::from_secs(10),
        "budget+grace ({worst_case:?}) must stay under the client request timeout"
    );
    // #14380: the row's own timer is the only one, so it is the doctor row bound.
    assert_eq!(worst_case, ROW_BUDGET);
}

/// #12500 (D-B): a partial walk is a bounded `Unknown` that states the measured
/// floor and what went unmeasured — never `Ok`, and inside the row's ceiling.
///
/// Why: acceptance 1 of #12500 allows a bounded partial result that states what
/// was not measured. This row already gives one; the test pins it so a later
/// change cannot turn it back into a bare timeout or a healthy-looking `Ok`.
/// What: two real worktrees, one of whose directories is gone, so its bytes
/// cannot be measured. The slow case also holds the pull-request lookup past
/// the classify budget, so the later worktrees go uninspected; the fast case
/// resolves the live branch as open, which reaches the UNDETERMINED branch.
#[tokio::test]
async fn a_partial_worktree_disk_walk_is_a_bounded_unknown_naming_what_was_not_measured() {
    let ceiling = SURVEY_TIMEOUT + SURVEY_TIMEOUT + SURVEY_TIMEOUT_GRACE;
    for slow in [true, false] {
        let fx = GitWorktreeFixture::new();
        let live = fx.add_worktree("disk-12500-live");
        std::fs::write(live.join("payload.bin"), vec![0u8; 64 * 1024]).expect("payload");
        let gone = fx.add_worktree("disk-12500-gone");
        std::fs::remove_dir_all(&gone).expect("remove the second worktree's directory");

        let started = std::time::Instant::now();
        let check = check_worktree_disk_with_index(
            ROW_BUDGET,
            Some(&fx.repos_root),
            &LiveClaims::foreign(Vec::new()),
            move |_: &Path| {
                if slow {
                    // Longer than the classify budget: the rest go uninspected.
                    std::thread::sleep(SURVEY_TIMEOUT + std::time::Duration::from_millis(300));
                }
                PrIndex::from_json(
                    r#"[{"number": 12500, "headRefName": "session/disk-12500-live", "state": "OPEN"}]"#,
                    400,
                )
            },
            &[],
        )
        .await;
        let elapsed = started.elapsed();

        let msg = &check.message;
        assert_eq!(check.status, CheckStatus::Unknown, "slow={slow}: {msg}");
        assert!(
            elapsed < ceiling,
            "slow={slow}: took {elapsed:?}, ceiling {ceiling:?}"
        );
        assert!(
            msg.contains("total disk use UNKNOWN — at least"),
            "slow={slow}: {msg}"
        );
        assert!(msg.contains("went unmeasured"), "slow={slow}: {msg}");
        if slow {
            assert!(msg.contains("NOT INSPECTED"), "slow={slow}: {msg}");
        } else {
            assert!(msg.contains("UNDETERMINED"), "slow={slow}: {msg}");
        }
    }
}

// ---------------------------------------------------------------------------
// #14380 — the registry scan itself does not finish
// ---------------------------------------------------------------------------

/// The row a survey of `repos_root` and `adopted` renders when every git call
/// must end by `deadline`: the probe's own composition, on this thread.
fn row_with_git_deadline(
    repos_root: &Path,
    adopted: &[PathBuf],
    deadline: std::time::Instant,
) -> DoctorCheck {
    let survey = crate::core::bounded_proc::with_deadline(deadline, || {
        survey_with_index(
            repos_root,
            &LiveClaims::foreign(Vec::new()),
            &|_: &Path| merged_index("session/disk-14380", 14380),
            &|_| AgentDelegationState::Unknown,
            SurveyBudget::default(),
            false,
            &Default::default(),
            adopted,
        )
    });
    build_worktree_disk_check(&survey)
}

/// Assert the row for a scan that did not finish: `Unknown`, named as
/// incomplete, and carrying no figure worded as the total.
fn assert_scan_incomplete(check: &DoctorCheck) {
    let msg = &check.message;
    assert_eq!(check.status, CheckStatus::Unknown, "{msg}");
    assert!(msg.contains("scan incomplete"), "{msg}");
    assert!(
        !msg.contains("no git-registered worktrees"),
        "unread projects are not an empty workspace: {msg}"
    );
}

/// 🔴 #14380: worktrees listed before the limit are a part of the workspace.
/// Even with every one measured and one reclaimable, the row is `Unknown` and
/// its figure a floor; the reclaim command is still named.
#[test]
fn worktree_disk_check_never_reports_an_incomplete_scan_as_a_total() {
    for reclaimable in [true, false] {
        let (pr, verdict) = if reclaimable {
            (
                BranchPrState::Merged { pr: 7 },
                ReclaimVerdict::Reclaimable { pr: 7 },
            )
        } else {
            (
                BranchPrState::Open { pr: 7 },
                ReclaimVerdict::blocked(ReclaimGate::PrState, "PR #7 is still open"),
            )
        };
        let mut s = survey_of(vec![candidate(Some(4 << 30), pr, verdict)]);
        s.scan_incomplete = true;
        let check = build_worktree_disk_check(&s);
        assert_scan_incomplete(&check);
        let msg = &check.message;
        assert!(
            msg.contains("total disk use UNKNOWN — at least 4.0 GiB"),
            "{msg}"
        );
        assert!(!msg.contains("4.0 GiB across 1 worktree(s);"), "{msg}");
        assert_eq!(msg.contains("--merged-prs"), reclaimable, "{msg}");
    }
}

/// Replace `repo`'s `HEAD` with a FIFO nobody writes, so every git command
/// there blocks until it is killed.
#[cfg(unix)]
fn wedge_git_in(repo: &Path) {
    let head = repo.join(".git/HEAD");
    std::fs::remove_file(&head).expect("remove HEAD");
    nix::unistd::mkfifo(&head, nix::sys::stat::Mode::S_IRWXU).expect("mkfifo HEAD");
}

/// 🔴 #14380: the deadline has passed before any project is read, so the list
/// is empty. An empty list from an unread workspace is not "no worktrees".
#[test]
fn worktree_14380_an_expired_deadline_reports_scan_incomplete_not_ok() {
    let fx = GitWorktreeFixture::new();
    fx.add_worktree("disk-14380");
    let check = row_with_git_deadline(&fx.repos_root, &[], std::time::Instant::now());
    assert_scan_incomplete(&check);
}

/// 🔴 #14380: the limit passes while git is reading the LAST project, so the
/// list holds the first project only.
///
/// What: adopted checkouts are always scanned after the repos root, so the
/// wedged one is last. Its git never answers; the deadline ends it. A machine
/// too slow to finish the first project gives the same row.
#[cfg(unix)]
#[test]
fn worktree_14380_a_limit_passing_in_the_last_project_reports_scan_incomplete() {
    let first = GitWorktreeFixture::new();
    first.add_worktree("disk-14380");
    let last = GitWorktreeFixture::new();
    last.add_worktree("disk-14380-last");
    wedge_git_in(&last.repo);
    let check = row_with_git_deadline(
        &first.repos_root,
        std::slice::from_ref(&last.repo),
        std::time::Instant::now() + std::time::Duration::from_secs(4),
    );
    assert_scan_incomplete(&check);
}

/// 🔴 #14380: the same through the probe's entry point, whose outer timeout
/// fires at the instant the last git call is killed. Whichever of the two
/// answers, the row names the scan as incomplete.
#[cfg(unix)]
#[tokio::test]
async fn worktree_14380_a_scan_stuck_past_the_ceiling_reports_scan_incomplete() {
    let fx = GitWorktreeFixture::new();
    fx.add_worktree("disk-14380");
    wedge_git_in(&fx.repo);
    let check = check_worktree_disk_with_index(
        ROW_BUDGET,
        Some(&fx.repos_root),
        &LiveClaims::foreign(Vec::new()),
        |_: &Path| merged_index("session/disk-14380", 14380),
        &[],
    )
    .await;
    assert_scan_incomplete(&check);
}

/// 🔴 #14380: the row's own timer fires while git is still reading a project.
///
/// Why: `tm doctor` once wrapped this probe in a second timer of the same
/// length, which sometimes fired first with a row that did not say "scan
/// incomplete".
/// What: production's row with a shorter limit. The wedged git runs until its
/// own 8 s deadline, so the row's timer always fires first.
#[cfg(unix)]
#[tokio::test]
async fn worktree_14380_the_row_timer_firing_mid_scan_reports_scan_incomplete() {
    let fx = GitWorktreeFixture::new();
    fx.add_worktree("disk-14380");
    wedge_git_in(&fx.repo);
    let check = check_worktree_disk_with_index(
        Duration::from_millis(500),
        Some(&fx.repos_root),
        &LiveClaims::foreign(Vec::new()),
        |_: &Path| merged_index("session/disk-14380", 14380),
        &[],
    )
    .await;
    assert_scan_incomplete(&check);
}

/// Run the test named `test` again in a process of its own, where `git` is a
/// wrapper that misbehaves in a checkout holding a marker file.
///
/// Why: git is resolved through `$PATH`, and changing this process's `$PATH`
/// would reach every other test.
/// What: `None` inside the child process, which runs the test's body. `Some`
/// in the parent, once the child has passed. The markers are `.git/hold-pipe`
/// (git answers and exits, but a process it left behind holds its stdout) and
/// `.git/kill-git` (a signal ends git before it answers).
#[cfg(unix)]
fn passed_with_faulty_git(test: &str) -> Option<()> {
    const IN_CHILD: &str = "TM_TEST_14380_FAULTY_GIT";
    if std::env::var_os(IN_CHILD).is_some() {
        return None;
    }
    let bin = TempDir::new().expect("tempdir");
    let path = std::env::var("PATH").expect("PATH");
    let script = format!(
        "#!/bin/sh\n\
         PATH='{path}'; export PATH\n\
         for a in \"$@\"; do\n\
         if [ -e \"$a/.git/kill-git\" ]; then kill -9 $$; fi\n\
         if [ -e \"$a/.git/hold-pipe\" ]; then sleep 30 & fi\n\
         done\n\
         exec git \"$@\"\n"
    );
    trusty_common::exec_stub::write_executable(&bin.path().join("git"), script).expect("wrapper");
    let module = module_path!().split_once("::").expect("crate path").1;
    let out = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args([&format!("{module}::{test}"), "--exact", "--nocapture"])
        .env(IN_CHILD, "1")
        .env("PATH", format!("{}:{path}", bin.path().display()))
        .output()
        .expect("run the test in its own process");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(())
}

/// The row over two projects, with `marker` in the checkouts `faulty` selects.
/// Each project lists two entries: its main checkout and one worktree. No time
/// limit is near.
#[cfg(unix)]
fn row_with_faulty_git(marker: &str, faulty: [bool; 2]) -> DoctorCheck {
    let fixtures = [GitWorktreeFixture::new(), GitWorktreeFixture::new()];
    for (fx, faulty) in fixtures.iter().zip(faulty) {
        fx.add_worktree("disk-14380");
        if faulty {
            std::fs::write(fx.repo.join(".git").join(marker), "").expect("marker");
        }
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(600);
    row_with_git_deadline(
        &fixtures[0].repos_root,
        std::slice::from_ref(&fixtures[1].repo),
        deadline,
    )
}

/// 🔴 #14380: git exits in one of two projects, but its output is never read,
/// so the other project's figure is not the total. No time limit was involved,
/// so the row does not name one.
#[cfg(unix)]
#[test]
fn worktree_14380_a_held_pipe_in_one_project_reports_scan_incomplete() {
    let me = "worktree_14380_a_held_pipe_in_one_project_reports_scan_incomplete";
    if passed_with_faulty_git(me).is_some() {
        return;
    }
    let control = row_with_faulty_git("hold-pipe", [false, false]);
    let msg = &control.message;
    assert!(msg.contains("across 4 worktree(s)"), "control: {msg}");
    assert!(!msg.contains("scan incomplete"), "control: {msg}");

    let check = row_with_faulty_git("hold-pipe", [false, true]);
    assert_scan_incomplete(&check);
    let msg = &check.message;
    assert!(msg.contains("the 2 worktree(s) listed"), "{msg}");
    assert!(
        !msg.contains("limit") && !msg.contains("timed out"),
        "{msg}"
    );
}

/// 🔴 #14380: the same in every project, so the list is empty. It is not `Ok`.
#[cfg(unix)]
#[test]
fn worktree_14380_a_held_pipe_in_every_project_reports_scan_incomplete() {
    let me = "worktree_14380_a_held_pipe_in_every_project_reports_scan_incomplete";
    if passed_with_faulty_git(me).is_some() {
        return;
    }
    let check = row_with_faulty_git("hold-pipe", [true, true]);
    assert_scan_incomplete(&check);
    let msg = &check.message;
    assert!(msg.contains("none was listed"), "{msg}");
    assert!(
        !msg.contains("limit") && !msg.contains("timed out"),
        "{msg}"
    );
}

/// 🔴 #14380: a git ended by a signal did not exit, so it did not answer.
#[cfg(unix)]
#[test]
fn worktree_14380_a_git_killed_by_a_signal_reports_scan_incomplete() {
    let me = "worktree_14380_a_git_killed_by_a_signal_reports_scan_incomplete";
    if passed_with_faulty_git(me).is_some() {
        return;
    }
    assert_scan_incomplete(&row_with_faulty_git("kill-git", [false, true]));
    assert_scan_incomplete(&row_with_faulty_git("kill-git", [true, true]));
}

/// #14380: a git that answered with an error is not a git whose answer
/// was never read. A project git cannot read does not make the scan incomplete.
#[test]
fn worktree_14380_a_genuine_git_failure_is_not_scan_incomplete() {
    let root = TempDir::new().expect("tempdir");
    std::fs::create_dir_all(root.path().join("owner/not-a-repo")).expect("plain directory");
    std::fs::create_dir_all(root.path().join("owner/broken/.git")).expect("broken checkout");
    let deleted = root.path().join("deleted-checkout");
    // Far enough away that only git's own answers decide the row.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
    let check = row_with_git_deadline(root.path(), &[deleted], deadline);
    assert_eq!(check.status, CheckStatus::Ok, "{}", check.message);
    assert!(
        !check.message.contains("scan incomplete"),
        "{}",
        check.message
    );
}
