//! What the reads of one repository say to do.
//!
//! Why: a repository is changed only when all its reads are whole, so the
//! reads and the decisions sit apart from the writes (#14154).
//! What: [`read_repo`] returns a [`Plan`] and changes nothing. A tracked issue
//! is judged by [`judge`]. An issue whose task is closed gets a new task under
//! the same key when it was reopened since ([`reopened_since`]), with or
//! without its label and also when it is closed again already.
//! Test: `a_reopened_issue_has_one_live_task_again_and_goes_overdue`,
//! `a_reopened_issue_closed_again_clears_on_new_evidence_only`,
//! `an_issue_reopened_after_a_hand_closed_task_gets_a_live_task`,
//! `a_backfill_of_180_issues_stays_inside_the_request_bound` (tests/merge_check.rs).

use std::collections::{BTreeMap, HashMap, HashSet};

use super::ARCHITECT;
use super::evidence;
use super::github::{Client, Issue, MAX_CHECKS, ReadError, Reopened};
use super::ledger::{Closed, Key, Snapshot, Task};
use super::report::{Memory, OPEN, PENDING};
use crate::classify::alerts::iso;
use crate::il::store::session_ok;
use crate::sched::slot::parse_iso;

/// A changed-issue read starts this long before the last one, for clock skew.
const OVERLAP_S: i64 = 3600;
/// A comment this long before the close still belongs to it.
const CLOSING_S: i64 = 3600;
/// The most requests one issue needs: itself, its comments, its events.
const PER_ISSUE: usize = 3;

/// What one repository's reads say to do.
pub(super) struct Plan {
    pub(super) repo: String,
    /// `(repo, number, owner)` of the tasks to add.
    pub(super) add: Vec<(String, u64, String)>,
    /// The tasks to close, each with the time its issue was closed.
    pub(super) close: Vec<(Task, String)>,
    /// What each tracked issue's state is now.
    pub(super) marks: BTreeMap<String, String>,
    /// Merged and open, not reopened, with a task that a person closed.
    pub(super) handled: Vec<Key>,
    /// Issues with a closed task that the run had no request left for.
    pub(super) recheck: Vec<Key>,
    /// Where the next changed-issue read starts.
    pub(super) cursor: String,
}

/// The session of the first `ws/` label that is a plain name, else the Architect.
fn owner(issue: &Issue) -> String {
    let ws = issue
        .labels
        .iter()
        .filter_map(|l| l.name.strip_prefix("ws/"));
    ws.into_iter()
        .find(|s| session_ok(s))
        .unwrap_or(ARCHITECT)
        .to_owned()
}

/// The numbers of the criteria the closing comments leave unproven, or `None`
/// when they do not fit one page. Only comments of the repository's own people
/// from [`CLOSING_S`] before `closed` on count.
fn unproven(
    rows: &[super::github::Comment],
    criteria: &[String],
    closed: i64,
    after: i64,
) -> Result<Vec<usize>, ReadError> {
    let mut texts = Vec::new();
    for c in rows {
        let at = parse_iso(&c.created_at)
            .ok_or_else(|| ReadError::Partial("a comment has no time".to_owned()))?;
        let ours = ["OWNER", "MEMBER", "COLLABORATOR"].contains(&c.author_association.as_str());
        if ours && at >= closed - CLOSING_S && at > after {
            texts.push((at, c.body.as_deref().unwrap_or("")));
        }
    }
    texts.sort_by_key(|(at, _)| *at);
    let texts: Vec<&str> = texts.into_iter().map(|(_, t)| t).collect();
    Ok(evidence::uncovered(criteria, &texts))
}

/// The mark of a closed issue: `None` when its evidence covers every criterion.
///
/// Why: a task clears on evidence, not on the close; see [`evidence`].
/// What: counts the requests it makes in `used`. The issue's events are read
/// only when the comments prove everything: evidence from before the last
/// reopening is then left out.
/// Test: `evidence_from_an_outsider_an_old_comment_or_a_later_failure_does_not_count`,
/// `an_issue_reopened_between_two_runs_clears_on_new_evidence_only`,
/// `over_100_closing_comments_go_to_a_person`, `not_planned_close_keeps_its_task`.
fn judge(
    client: &Client<'_>,
    env: &[(String, String)],
    repo: &str,
    issue: &Issue,
    used: &mut usize,
) -> Result<Option<String>, ReadError> {
    let doubt = |why: &str| Ok(Some(format!("closed without evidence: {why}")));
    if issue.state_reason.as_deref() != Some("completed") {
        return doubt("not closed as completed");
    }
    let criteria = match evidence::criteria(issue.body.as_deref().unwrap_or("")) {
        Ok(c) => c,
        Err(why) => return doubt(&format!("{why}; needs a person")),
    };
    let Some(closed) = issue.closed_at.as_deref().and_then(parse_iso) else {
        let why = format!("#{} has no close time", issue.number);
        return Err(ReadError::Partial(why));
    };
    *used += 1;
    let since = iso((closed - CLOSING_S) as f64);
    let Some(rows) = client.comments(env, repo, issue.number, &since)? else {
        return doubt("over 100 closing comments; needs a person");
    };
    let mut open = unproven(&rows, &criteria, closed, i64::MIN)?;
    if open.is_empty() {
        *used += 1;
        match client.reopened(env, repo, issue.number)? {
            Reopened::Never => return Ok(None),
            Reopened::At(t) => open = unproven(&rows, &criteria, closed, t)?,
            Reopened::Unknown => return doubt("too many events to read; needs a person"),
        }
    }
    if open.is_empty() {
        return Ok(None);
    }
    let open: Vec<String> = open.iter().map(usize::to_string).collect();
    doubt(&format!("criterion {}; needs a person", open.join(", ")))
}

/// True when `issue` was reopened after its task was `closed`.
///
/// Why: a reopened issue needs a live task again; a task that a person closed
/// under an open issue must not come back each day.
/// What: a task this job closed names the close it saw, so an open issue or
/// another close is a reopening. For any other task the events decide; when
/// they cannot be read whole, the issue counts as reopened.
/// Test: `an_issue_reopened_after_a_hand_closed_task_gets_a_live_task`,
/// `a_cleared_issue_that_is_only_edited_stays_cleared`.
fn reopened_since(
    client: &Client<'_>,
    env: &[(String, String)],
    repo: &str,
    issue: &Issue,
    closed: &Closed,
    used: &mut usize,
) -> Result<bool, ReadError> {
    if let Some(seen) = &closed.issue_closed {
        // An open issue has no close time.
        return Ok(issue.closed_at.as_ref() != Some(seen));
    }
    *used += 1;
    Ok(match client.reopened(env, repo, issue.number)? {
        Reopened::Never => false,
        Reopened::At(t) => closed.at.is_none_or(|at| t >= at),
        Reopened::Unknown => true,
    })
}

/// Every read of one repository, and what follows from it. Changes nothing.
///
/// Why: a repository is changed only when all its reads are whole.
/// What: reads the merged issues, then what changed since the last run. A
/// tracked issue in neither keeps its last mark, so an unchanged backlog costs
/// no request. One with no mark, or one the last run had no request left for,
/// is read alone; past [`MAX_CHECKS`] requests it waits for the next run.
/// Test: `github_read_errors_change_nothing_and_alert`,
/// `a_backfill_of_180_issues_stays_inside_the_request_bound`,
/// `a_task_stays_open_when_the_label_is_gone`.
pub(super) fn read_repo(
    client: &Client<'_>,
    env: &[(String, String)],
    repo: &str,
    snap: &Snapshot,
    memory: &Memory,
    now: i64,
) -> Result<Plan, ReadError> {
    let merged = client.merged(env, repo)?;
    let start = iso((now - OVERLAP_S) as f64);
    let lower = repo.to_lowercase();
    let since = memory.cursors.get(&lower).unwrap_or(&start);
    let changed = client.changed(env, repo, since)?;
    let cursor = match changed.issues.last().filter(|_| changed.behind) {
        Some(last) if parse_iso(&last.updated_at).is_some() => last.updated_at.clone(),
        Some(_) => return Err(ReadError::Partial("a changed issue has no time".to_owned())),
        None => start.clone(),
    };
    let changed: HashMap<u64, Issue> = changed.issues.into_iter().map(|i| (i.number, i)).collect();
    let mut plan = Plan {
        repo: lower.clone(),
        add: Vec::new(),
        close: Vec::new(),
        marks: BTreeMap::new(),
        handled: Vec::new(),
        recheck: Vec::new(),
        cursor,
    };
    let live: HashSet<&Key> = snap.live.iter().map(|t| &t.key).collect();
    // Issues without a live task but with a closed one; the row when it is known.
    let mut past: BTreeMap<u64, Option<&Issue>> = memory
        .recheck
        .iter()
        .filter_map(|k| Key::parse(k).filter(|k| k.repo == lower))
        .map(|k| (k.n, None))
        .collect();
    past.extend(changed.iter().map(|(n, i)| (*n, Some(i))));
    let mut open = HashSet::new();
    for issue in &merged {
        let key = Key::new(repo, issue.number);
        if !open.insert(key.clone()) {
            continue;
        }
        plan.marks.insert(key.to_string(), OPEN.to_owned());
        if live.contains(&key) {
            continue;
        }
        if !snap.archived.contains_key(&key) {
            plan.add.push((repo.to_owned(), issue.number, owner(issue)));
        } else if memory.handled.contains(&key.to_string()) && !past.contains_key(&key.n) {
            plan.handled.push(key);
        } else {
            past.insert(key.n, Some(issue));
        }
    }
    let mut used = 0;
    for task in snap.live.iter().filter(|t| t.key.repo == lower) {
        let name = task.key.to_string();
        if open.contains(&task.key) {
            continue;
        }
        let last = memory.marks.get(&name).filter(|m| *m != PENDING);
        let seen = changed.get(&task.key.n);
        if let (None, Some(last)) = (seen, last) {
            plan.marks.insert(name, last.clone());
            continue;
        }
        if used + PER_ISSUE > MAX_CHECKS {
            plan.marks.insert(name, PENDING.to_owned());
            continue;
        }
        let single;
        let issue = match seen {
            Some(issue) => issue,
            None => {
                used += 1;
                single = match client.issue(env, repo, task.key.n) {
                    Ok(issue) => issue,
                    Err(ReadError::Missing(_)) => {
                        let mark = "the issue cannot be found; needs a person";
                        plan.marks.insert(name, mark.to_owned());
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                &single
            }
        };
        let mark = match issue.state.as_str() {
            "open" => Some(OPEN.to_owned()),
            "closed" => judge(client, env, repo, issue, &mut used)?,
            other => return Err(ReadError::Partial(format!("issue state {other:?}"))),
        };
        match mark {
            Some(mark) => drop(plan.marks.insert(name, mark)),
            None => {
                let at = issue.closed_at.clone().unwrap_or_default();
                plan.close.push((task.clone(), at));
            }
        }
    }
    for (n, row) in past {
        let key = Key::new(repo, n);
        let Some(closed) = snap.archived.get(&key).filter(|_| !live.contains(&key)) else {
            continue;
        };
        if used + PER_ISSUE > MAX_CHECKS {
            plan.recheck.push(key);
            continue;
        }
        let single;
        let issue = match row {
            Some(issue) => issue,
            None => {
                used += 1;
                single = match client.issue(env, repo, n) {
                    Ok(issue) => issue,
                    Err(ReadError::Missing(_)) => continue,
                    Err(e) => return Err(e),
                };
                &single
            }
        };
        if reopened_since(client, env, repo, issue, closed, &mut used)? {
            // The next run reads a closed one alone and judges it like any other.
            let mark = if issue.state == "open" { OPEN } else { PENDING };
            plan.marks.insert(key.to_string(), mark.to_owned());
            plan.add.push((repo.to_owned(), n, owner(issue)));
        } else if open.contains(&key) {
            plan.handled.push(key);
        }
    }
    Ok(plan)
}
