//! The routine checks of an instance and their failures, read from `ta`'s
//! plan store (#12800).
//!
//! Why: a check posts its result in an `event` thread, and other events have
//! such threads too, so the thread file alone does not say that it is a
//! check's. A check that could not look at the mailbox has no thread at all;
//! only the store has its reason. The owner must see both.
//! What: [`CheckRuns::read`] folds `<home>/stores/plans.jsonl`: the title of
//! every plan created with a check, and one [`Turn`] per failure. A failure is
//! listed once, until the check works again or fails for another reason. A
//! look that found nothing new gives nothing. The path must stay under the
//! instance home; at most [`MAX_PLAN_STORE_BYTES`] are read.
//! Test: `tests::the_check_records_match_the_source`,
//! `turns_serves_a_check_result_and_no_other_event`,
//! `turns_serves_a_check_failure_once_and_nothing_new_never`
//! (`tests/assistants_routes.rs`).

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;

use serde::Deserialize;
use serde::de::IgnoredAny;
use tracing::warn;

use super::plans_cli::hide_paths;
use super::scheduled::{SCHEDULED_ORIGIN, Scheduled, canonical, plan_id_of};
use super::turns::{CheckRun, STORES_DIR, Turn, read_window};

/// The plan store's file name (`plan/store.rs` `PLANS_FILE`).
/// Test: `tests::the_check_records_match_the_source`.
pub const PLANS_FILE: &str = "plans.jsonl";

/// The error of a slot whose plan the owner paused or deleted meanwhile
/// (`plan/tick.rs` `CANCELLED`): the owner's own act, not a failure.
/// Test: `tests::the_check_records_match_the_source`.
pub const CANCELLED: &str = "plan deleted or paused after its claim; not posted";

/// Most plan-store bytes read per request, from the end: 64 MiB. The store is
/// not compacted; a longer one sets `truncated`, and a check whose `created`
/// line is cut off is not shown.
pub const MAX_PLAN_STORE_BYTES: u64 = 64 * 1024 * 1024;

/// The fields of a store line this module reads (`plan/record.rs`
/// `PlanRecord`). Unknown fields are allowed.
/// Test: `tests::the_check_records_match_the_source`.
#[derive(Debug, Deserialize)]
struct Line {
    kind: String,
    id: String,
    at: String,
    #[serde(default)]
    title: String,
    /// On a `created` line: the plan is a check.
    #[serde(default)]
    check: Option<IgnoredAny>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

/// One check, as far as the store was read.
#[derive(Debug)]
struct Check {
    title: String,
    /// The reason of the failure listed last; `None` once it worked again.
    failing: Option<String>,
}

/// The checks of one instance and their newest failures.
#[derive(Debug, Default)]
pub(super) struct CheckRuns {
    checks: BTreeMap<String, Check>,
    /// At most the `limit` of the read, oldest first.
    pub(super) failures: VecDeque<Turn>,
}

impl CheckRuns {
    /// Fold the plan store under `home`, keeping the newest `limit` failures.
    ///
    /// What: a missing store is empty. A store that cannot be read, and each
    /// line that does not parse, adds one to `out.skipped`; every failure
    /// listed adds one to `out.total`.
    /// Test: see the module doc.
    pub(super) fn read(home: &Path, limit: usize, out: &mut Scheduled) -> Self {
        let mut runs = Self::default();
        let Some(real_home) = canonical(home, "home", out) else {
            return runs;
        };
        let store = real_home.join(STORES_DIR).join(PLANS_FILE);
        let Some(store) = canonical(&store, "plan store", out) else {
            return runs;
        };
        let read = match store.starts_with(&real_home) {
            true => read_window(&store, MAX_PLAN_STORE_BYTES, "the plan store"),
            false => Err(std::io::Error::other("path outside the home")),
        };
        let body = match read {
            Ok(Some(window)) => {
                out.truncated |= window.truncated;
                window.body
            }
            Ok(None) => return runs,
            Err(e) => {
                warn!(error = %e, "assistants: cannot read the plan store");
                out.skipped += 1;
                return runs;
            }
        };
        let hidden = [real_home.as_path(), home].map(|p| p.display().to_string());
        for line in body.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
            let Ok(line) = serde_json::from_slice::<Line>(line) else {
                out.skipped += 1;
                continue;
            };
            if let Some(mut turn) = runs.take(line) {
                for path in &hidden {
                    turn.answer = turn.answer.replace(path, "<assistant home>");
                }
                turn.answer = hide_paths(&turn.answer, Path::new(""));
                out.total += 1;
                runs.failures.push_back(turn);
                if runs.failures.len() > limit {
                    runs.failures.pop_front();
                }
            }
        }
        runs
    }

    /// Fold one line; the turn to list when it is a new failure of a check.
    fn take(&mut self, line: Line) -> Option<Turn> {
        if line.kind == "created" {
            if line.check.is_some() {
                self.checks.entry(line.id).or_insert(Check {
                    title: line.title,
                    failing: None,
                });
            }
            return None;
        }
        if line.kind != "settled" {
            return None;
        }
        let check = self.checks.get_mut(&line.id)?;
        if line.state.as_deref() != Some("failed") {
            check.failing = None;
            return None;
        }
        let why = line.error.unwrap_or_else(|| "no reason recorded".into());
        if why == CANCELLED || check.failing.as_ref() == Some(&why) {
            return None;
        }
        let answer =
            format!("This check failed: {why}. The next run looks for the same messages again.");
        check.failing = Some(why);
        Some(turn_of(line.id, &check.title, line.at, None, answer, true))
    }

    /// The title of the check that owns the event thread `key`, `None` when
    /// the key is not a slot of a check in this store.
    /// Test: `turns_serves_a_check_result_and_no_other_event`
    /// (`tests/assistants_routes.rs`).
    pub(super) fn title_of(&self, key: &str) -> Option<&str> {
        let (_, slot) = key.split_once('@')?;
        slot.parse::<i64>().ok()?;
        let check = self.checks.get(&plan_id_of(key)?)?;
        Some(&check.title)
    }
}

/// The served turn of one check run. Its question is the check's name: the
/// text the model got also holds every message as a data block.
pub(super) fn turn_of(
    plan: String,
    title: &str,
    at: String,
    asked_at: Option<String>,
    answer: String,
    failed: bool,
) -> Turn {
    Turn {
        at,
        asked_at,
        question: format!("Routine check \"{title}\""),
        answer,
        thread_key: None,
        origin: Some(SCHEDULED_ORIGIN.to_string()),
        plan: Some(plan),
        check: Some(CheckRun {
            title: title.to_string(),
            failed,
        }),
    }
}
