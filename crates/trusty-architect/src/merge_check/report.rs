//! The job's memory, its list and its alerts.
//!
//! Why: the Architect gets one list a day, and an issue must not drop off it
//! because a write failed (#14154).
//! What: [`Memory`] is `local/meta/merge-check.json`: the alert days, the
//! issues already announced, the last mark of each tracked issue and the read
//! position per repository. [`entries`] is the list: closed without evidence,
//! overdue ([`OVERDUE_D`] days, [`BLOCKED_D`] with a named blocker), new, or
//! open with a task that a person closed. [`raise`] writes the whole list to
//! `local/meta/merge-check-list.md`, then one alert that names as many issues
//! as fit; an issue counts as announced only after both writes.
//! [`raise_failure`] keeps its day in the alert file itself, so it works when
//! the memory is what failed.
//! Test: `second_run_adds_no_task_and_no_alert`,
//! `a_new_issue_after_todays_alert_is_named_the_next_day`,
//! `overdue_is_seven_days_or_thirty_with_a_named_blocker`,
//! `a_failed_alert_write_is_an_error_and_the_issue_is_named_later`.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::ledger::{Key, Snapshot};
use super::plan::Plan;
use crate::classify::alerts::{Alert, clean};
use crate::poller::append_alerts;
use crate::sched::Layout;
use crate::sched::fresh::meta_alert;
use crate::sched::slot::day_key;
use crate::sched::state::write_atomic;

/// The mark of an open issue.
pub(super) const OPEN: &str = "open";
/// The mark of an issue the run had no request left for.
pub(super) const PENDING: &str = "pending";
/// Days until a task without a named blocker is overdue.
const OVERDUE_D: i64 = 7;
/// Days until a task with a named blocker is overdue.
const BLOCKED_D: i64 = 30;
/// The fingerprint of the list alert.
const LIST_FP: &str = "merge-check";

/// `merge-check.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Memory {
    /// The UTC day of the last list alert.
    #[serde(default)]
    pub(super) alerted: String,
    /// Issues a list alert has named as new or closed by hand.
    #[serde(default)]
    pub(super) announced: BTreeSet<String>,
    /// The last mark of each tracked issue.
    #[serde(default)]
    pub(super) marks: BTreeMap<String, String>,
    /// Merged, open and not reopened issues with a task that a person closed.
    #[serde(default)]
    pub(super) handled: BTreeSet<String>,
    /// Issues with a closed task that no request was left for.
    #[serde(default)]
    pub(super) recheck: BTreeSet<String>,
    /// Per repository, where the next changed-issue read starts.
    #[serde(default)]
    pub(super) cursors: BTreeMap<String, String>,
}

/// One line of the list.
pub(super) struct Entry {
    key: String,
    why: String,
    /// Listed until announced, then dropped.
    once: bool,
}

impl Memory {
    /// Reads the memory; a missing file is a first run, a bad one an error.
    pub(super) fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(t) => serde_json::from_str(&t).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    pub(super) fn save(&self, path: &Path) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        write_atomic(path, text.as_bytes()).map_err(|e| e.to_string())
    }

    /// Takes over what a whole read of one repository found.
    pub(super) fn take(&mut self, plan: Plan) {
        let ours = |key: &str| key.rsplit_once('#').is_some_and(|(r, _)| r == plan.repo);
        self.marks.retain(|k, _| !ours(k));
        self.handled.retain(|k| !ours(k));
        self.recheck.retain(|k| !ours(k));
        self.marks.extend(plan.marks);
        self.handled.extend(plan.handled.iter().map(Key::to_string));
        self.recheck.extend(plan.recheck.iter().map(Key::to_string));
        for (repo, n, _) in &plan.add {
            // A reopened issue is new again.
            self.announced.remove(&Key::new(repo, *n).to_string());
        }
        self.cursors.insert(plan.repo, plan.cursor);
    }

    /// Forgets issues with no live task and no closed-by-hand note.
    pub(super) fn keep(&mut self, snap: &Snapshot) {
        let live: HashSet<String> = snap.live.iter().map(|t| t.key.to_string()).collect();
        self.marks.retain(|k, _| live.contains(k));
        let handled = &self.handled;
        self.announced
            .retain(|k| live.contains(k) || handled.contains(k));
    }
}

/// Today's list; see the module doc.
pub(super) fn entries(snap: &Snapshot, memory: &Memory, now: i64) -> Vec<Entry> {
    let mut out = Vec::new();
    for t in &snap.live {
        let key = t.key.to_string();
        let days = t.created.map(|c| (now - c) / 86_400);
        let limit = if t.blocked { BLOCKED_D } else { OVERDUE_D };
        let mark = memory
            .marks
            .get(&key)
            .filter(|m| *m != OPEN && *m != PENDING);
        let (why, once) = match (mark, days) {
            (Some(mark), _) => (mark.clone(), false),
            (None, None) => ("overdue: its task has no date".to_owned(), false),
            (None, Some(d)) if d >= limit => {
                let named = if t.blocked { "named" } else { "no" };
                (format!("overdue: open {d} days, {named} blocker"), false)
            }
            _ if !memory.announced.contains(&key) => ("new: no check yet".to_owned(), true),
            _ => continue,
        };
        let id = if t.id.is_empty() {
            "not added yet"
        } else {
            &t.id
        };
        let why = format!("{why} (task {id}, with {})", t.to);
        out.push(Entry { key, why, once });
    }
    for key in memory.handled.difference(&memory.announced) {
        out.push(Entry {
            key: key.clone(),
            why: "open, but its task was closed by hand; no new one is added".to_owned(),
            once: true,
        });
    }
    out
}

/// The list as text, one issue per line.
pub(super) fn text(list: &[Entry]) -> String {
    list.iter()
        .map(|e| format!("- {}: {}\n", e.key, e.why))
        .collect()
}

fn append(layout: &Layout, alert: &Alert) -> Result<(), String> {
    let path = layout.alerts();
    let dir = path.parent().map_or(Ok(()), std::fs::create_dir_all);
    dir.and_then(|()| append_alerts(&path, std::slice::from_ref(alert)))
        .map_err(|e| format!("alert not written, {}: {e}", path.display()))
}

/// Raises today's list alert unless it is out already or the list is empty.
///
/// Test: `planted_merged_issue_gets_one_task_and_one_alert`,
/// `a_new_issue_after_todays_alert_is_named_the_next_day`.
///
/// # Errors
/// A failed list or alert write; nothing is then marked as announced.
pub(super) fn raise(
    layout: &Layout,
    memory: &mut Memory,
    list: &[Entry],
    now: i64,
) -> Result<bool, String> {
    let today = day_key(now);
    if list.is_empty() || memory.alerted == today {
        return Ok(false);
    }
    let doc = format!("# Merged issues without a check, {today}\n\n{}", text(list));
    write_atomic(&layout.merge_check_list(), doc.as_bytes()).map_err(|e| e.to_string())?;
    let names: Vec<&str> = list.iter().map(|e| e.key.as_str()).collect();
    // The alert is cut at its length limit, so the count and the file come first.
    let detail = format!(
        "{} merged issue(s) need a check, list in local/meta/merge-check-list.md: {}",
        list.len(),
        names.join(" ")
    );
    append(layout, &meta_alert(now, LIST_FP, &detail))?;
    memory.alerted = today;
    let once = list.iter().filter(|e| e.once);
    memory.announced.extend(once.map(|e| e.key.clone()));
    Ok(true)
}

/// Raises the day's one failure alert.
///
/// Test: `github_read_errors_change_nothing_and_alert`,
/// `an_unreadable_ledger_changes_nothing_and_alerts`.
///
/// # Errors
/// The alert file cannot be read or written.
pub(super) fn raise_failure(layout: &Layout, failed: &[String], now: i64) -> Result<(), String> {
    let fingerprint = format!("{LIST_FP}-failed|{}", day_key(now));
    let path = layout.alerts();
    match std::fs::read(&path) {
        Ok(b) if String::from_utf8_lossy(&b).contains(&fingerprint) => return Ok(()),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("alert not written, {}: {e}", path.display())),
    }
    let detail = format!(
        "merge-check failed, {} fault(s), log in local/logs/jobs/merge-check: {}",
        failed.len(),
        clean(&failed.join("; "))
    );
    append(layout, &meta_alert(now, &fingerprint, &detail))
}
