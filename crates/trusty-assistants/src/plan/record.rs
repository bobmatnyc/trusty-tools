//! One line of the plan store (#12835).
//!
//! Why: split out of `store` for the SLOC cap when a plan got its optional
//! check (#12800); the record types are otherwise unchanged.
//! What: [`PlanRecord`], its format version and its [`JsonlRecord`] impl.
//! Test: `super::tests::store_tests`, `super::tests::check_store_tests`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::check::{CheckNote, CheckSpec, PlanEdit};
use super::rule::Rule;
use super::store::RunState;
use crate::handoff::ledger::JsonlRecord;

/// Record format version written by this build.
pub const PLAN_RECORD_VERSION: u32 = 1;

/// One plan store line.
/// Test: `super::tests::store_tests::a_restart_reads_the_same_fold`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PlanRecord {
    /// A new plan, with its first next run.
    Created {
        v: u32,
        id: String,
        at: DateTime<Utc>,
        assistant: String,
        title: String,
        instruction: String,
        rule: Rule,
        tz: String,
        next_run: Option<DateTime<Utc>>,
        /// #12837: a recurring check; a missed gap is skipped, not run.
        #[serde(default, skip_serializing_if = "is_false")]
        monitor: bool,
        /// #13112: the ta-chat thread whose card created the plan; absent on
        /// an older line and on a plan made anywhere else.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin_thread: Option<String>,
        /// #12800: look for new items first; absent on an ordinary plan.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        check: Option<CheckSpec>,
        /// #12800: a check plan's next run; `next_run` is then null
        /// (`super::check::hide_from_older`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        check_run: Option<DateTime<Utc>>,
    },
    /// The plan stops being due until resumed.
    Paused {
        v: u32,
        id: String,
        at: DateTime<Utc>,
        /// #12800: an edit of a paused plan, which stays paused.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        edit: Option<PlanEdit>,
    },
    /// The plan is active again from `next_run`: the first slot after `at`,
    /// or for a `once` its one slot, which may be past (#14119).
    Resumed {
        v: u32,
        id: String,
        at: DateTime<Utc>,
        next_run: Option<DateTime<Utc>>,
        /// #12800: an edit of an active plan, which was not resumed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        edit: Option<PlanEdit>,
        /// #12800: a check plan's next run; `next_run` is then null
        /// (`super::check::hide_from_older`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        check_run: Option<DateTime<Utc>>,
    },
    /// The plan is gone for good.
    Deleted {
        v: u32,
        id: String,
        at: DateTime<Utc>,
    },
    /// #12836: `slot` was claimed and is about to be posted with thread
    /// `key`; the plan's next run moves to `next_run`. Written before the post.
    Fired {
        v: u32,
        id: String,
        at: DateTime<Utc>,
        slot: DateTime<Utc>,
        key: String,
        thread: String,
        next_run: Option<DateTime<Utc>>,
        /// #12837: earlier due slots this one run stood in for.
        #[serde(default, skip_serializing_if = "is_zero")]
        skipped: u32,
        /// #12800: the new items this slot posts, written before the post;
        /// with no item, the channels a Slack look has just listed for the
        /// first time (`super::check::CheckNote::is_listing`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        batch: Option<CheckNote>,
        /// #12800: a check plan's next run; `next_run` is then null
        /// (`super::check::hide_from_older`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        check_run: Option<DateTime<Utc>>,
    },
    /// #12837: `count` due slots were dropped without a run (a monitor's gap,
    /// or a `once` past its grace); the next run moves to `next_run`.
    Skipped {
        v: u32,
        id: String,
        at: DateTime<Utc>,
        count: u32,
        next_run: Option<DateTime<Utc>>,
        /// #12800: a check plan's next run; `next_run` is then null
        /// (`super::check::hide_from_older`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        check_run: Option<DateTime<Utc>>,
    },
    /// #12836: the post for `slot` finished.
    Settled {
        v: u32,
        id: String,
        at: DateTime<Utc>,
        slot: DateTime<Utc>,
        state: RunState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        /// #12800: what a check that is `done` found.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        check: Option<CheckNote>,
    },
}

impl PlanRecord {
    /// The plan id the record is about.
    pub fn id(&self) -> &str {
        match self {
            Self::Created { id, .. }
            | Self::Paused { id, .. }
            | Self::Resumed { id, .. }
            | Self::Deleted { id, .. }
            | Self::Fired { id, .. }
            | Self::Settled { id, .. }
            | Self::Skipped { id, .. } => id,
        }
    }
}

impl JsonlRecord for PlanRecord {
    const VERSION: u32 = PLAN_RECORD_VERSION;
    fn version(&self) -> u32 {
        match self {
            Self::Created { v, .. }
            | Self::Paused { v, .. }
            | Self::Resumed { v, .. }
            | Self::Deleted { v, .. }
            | Self::Fired { v, .. }
            | Self::Settled { v, .. }
            | Self::Skipped { v, .. } => *v,
        }
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}
