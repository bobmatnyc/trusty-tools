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
//! the first slot after `now`. #14119: [`resume_records`] applies the same
//! rule to a `once` plan resumed after its slot.
//! Test: `super::tests::catchup_tests`, `super::tests::resume_tests`.

use chrono::{DateTime, TimeDelta, Utc};

use super::PlanError;
use super::rule::{Rule, Schedule, next_run};
use super::store::{PLAN_RECORD_VERSION, Plan, PlanRecord, PlanState};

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
        // #14119: a resume within the grace accepted the slot, so the wait
        // for the next tick counts from the resume, not from the slot.
        // A resume past the grace accepted nothing: its `skipped` record may
        // be lost, and the plan is still missed.
        let from = plan.resumed_at.map_or(first, |at| at.max(first));
        return match from - first <= ONCE_GRACE && now - from <= ONCE_GRACE {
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

/// The records that resume `plan`, a paused plan, at `now` (#14119).
///
/// Why: a `once` plan has no slot after its own, so resuming it from "the
/// next slot" after its due time left it active and never due.
/// What: a recurring plan resumes at its first slot after `now`. A `once`
/// plan resumes at its one slot, due or not; when [`decide`] would skip that
/// slot at `now`, a `skipped` record follows and the plan is `missed`. A
/// `once` whose slot cannot be computed is an error, never a silent resume.
/// Test: `super::tests::resume_tests` — the whole module.
pub(super) fn resume_records(
    plan: &Plan,
    now: DateTime<Utc>,
) -> Result<Vec<PlanRecord>, PlanError> {
    let schedule = plan.schedule()?;
    let once = matches!(plan.rule, Rule::Once { .. });
    // `add` refuses a `once` whose slot is not after its creation.
    let after = if once { plan.created_at } else { now };
    let next = next_run(&schedule, after);
    if once && next.is_none() {
        return Err(PlanError::InvalidRule(
            "the plan's one run time cannot be computed; it was not resumed".to_string(),
        ));
    }
    let mut records = vec![PlanRecord::Resumed {
        v: PLAN_RECORD_VERSION,
        id: plan.id.clone(),
        at: now,
        next_run: next,
        edit: None,
        check_run: None,
    }];
    let due = Plan {
        state: PlanState::Active,
        next_run: next,
        resumed_at: None,
        ..plan.clone()
    };
    if let Decision::Skip { count, next_run } = decide(&due, now) {
        records.push(PlanRecord::Skipped {
            v: PLAN_RECORD_VERSION,
            id: plan.id.clone(),
            at: now,
            count,
            next_run,
            check_run: None,
        });
    }
    Ok(records)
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
