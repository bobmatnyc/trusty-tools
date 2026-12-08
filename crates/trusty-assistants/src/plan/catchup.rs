//! The missed-run rule: what a tick does with slots that fell due while
//! nothing ran (#12837).
//!
//! Why: after downtime a plan may have many due slots. Running each one
//! floods the assistant with stale turns; running none drops the work.
//! What: [`decide`] looks at one active plan at `now`. A recurring plan with
//! due slots runs once, for the latest due slot, and the earlier ones count
//! as misses; a monitor plan skips a gap of more than one due slot outright
//! and counts them all. A `once` plan runs if it is at most [`ONCE_GRACE`]
//! late, else it is skipped and becomes `missed`. Either way the next run is
//! the first slot after `now`.
//! Test: `super::tests::catchup_tests` — the whole module.

use chrono::{DateTime, TimeDelta, Utc};

use super::rule::{Rule, Schedule, next_run};
use super::store::{Plan, PlanState};

/// How late a `once` plan may still run.
/// Test: `super::tests::catchup_tests::a_once_plan_past_the_grace_is_missed_and_not_run`.
pub const ONCE_GRACE: TimeDelta = TimeDelta::hours(24);

/// The most due slots counted one by one; a longer gap is counted up to here.
const MAX_SCAN: u32 = 100_000;

/// What a tick does with one plan.
#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    /// Nothing is due.
    Wait,
    /// Post `slot`; `skipped` earlier due slots are counted as misses.
    Fire {
        slot: DateTime<Utc>,
        skipped: u32,
        next_run: Option<DateTime<Utc>>,
    },
    /// Post nothing; `count` due slots are counted as misses.
    Skip {
        count: u32,
        next_run: Option<DateTime<Utc>>,
    },
}

/// The tick's decision for `plan` at `now`.
/// Test: `super::tests::catchup_tests` — the whole module.
pub fn decide(plan: &Plan, now: DateTime<Utc>) -> Decision {
    let Some(first) = plan.next_run.filter(|t| *t <= now) else {
        return Decision::Wait;
    };
    if plan.state != PlanState::Active {
        return Decision::Wait;
    }
    let Ok(schedule) = plan.schedule() else {
        return Decision::Wait;
    };
    if matches!(plan.rule, Rule::Once { .. }) {
        return match now - first <= ONCE_GRACE {
            true => Decision::Fire {
                slot: first,
                skipped: 0,
                next_run: None,
            },
            false => Decision::Skip {
                count: 1,
                next_run: None,
            },
        };
    }
    let (latest, due) = due_slots(&schedule, first, now);
    let next = next_run(&schedule, now.max(latest));
    match plan.monitor && due > 1 {
        true => Decision::Skip {
            count: due,
            next_run: next,
        },
        false => Decision::Fire {
            slot: latest,
            skipped: due - 1,
            next_run: next,
        },
    }
}

/// The latest slot in `first..=now` and how many slots that range holds
/// (at least one, since `first <= now`).
fn due_slots(
    schedule: &Schedule,
    first: DateTime<Utc>,
    now: DateTime<Utc>,
) -> (DateTime<Utc>, u32) {
    if let Rule::Every { secs } = schedule.rule
        && let Ok(step) = i64::try_from(secs)
        && step > 0
    {
        let k = (now - first).num_seconds() / step;
        let latest = first
            .checked_add_signed(TimeDelta::seconds(k.saturating_mul(step)))
            .unwrap_or(first);
        return (
            latest,
            u32::try_from(k).unwrap_or(u32::MAX).saturating_add(1),
        );
    }
    let (mut latest, mut count) = (first, 1u32);
    while count < MAX_SCAN {
        match next_run(schedule, latest) {
            Some(t) if t <= now => {
                latest = t;
                count += 1;
            }
            _ => break,
        }
    }
    (latest, count)
}
