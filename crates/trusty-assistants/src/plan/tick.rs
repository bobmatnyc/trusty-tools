//! `ta plan tick`: post every due slot to its assistant once (#12836).
//!
//! Why: a due plan must reach its assistant exactly once per slot, even when
//! two ticks race or a tick dies between the post and its record.
//! What: [`tick_store`] claims, under one store lock, every due slot of an
//! active plan: it appends a `fired` record with the slot, the thread key
//! `plan_<id>@<slot_unix>` and the next run, so a second tick finds nothing
//! due. A slot fired more than [`RETRY_AFTER`] ago and never settled (a
//! crash) is claimed again with the same key; a younger one is in flight. Outside the lock each claim is posted to the assistant as one
//! thread turn (origin `task`); the threads repeated-key rule makes a re-post
//! of a key answer once. Each post ends in one `settled` record, `done` or
//! `failed`, so a failure is reported by the tick that ran it and never again.
//! #12837: which due slot runs, and which are skipped, is
//! [`super::catchup::decide`].
//! Test: `super::tests::tick_tests` — the whole module.

use std::path::Path;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serialize;

use super::PlanError;
use super::catchup::{Decision, decide};
use super::store::{PLAN_RECORD_VERSION, Plan, PlanFold, PlanRecord, PlanStore, RunState};
use crate::ask::{Origin, ThreadRef};
use crate::assistants::AssistantHome;

/// How long a fired, unsettled slot is taken to be in flight before a tick
/// posts it again (a racing tick must not post it a second time).
/// Test: `super::tests::tick_tests::a_slot_fired_but_never_settled_is_posted_again_with_its_key`.
pub const RETRY_AFTER: chrono::TimeDelta = chrono::TimeDelta::minutes(10);

/// Posts one thread turn to an assistant.
///
/// Why: the tick is tested with a fake; the real poster starts the
/// assistant's ask daemon.
#[async_trait::async_trait]
pub trait Poster: Send + Sync {
    /// Post `text` to `assistant` in `thread`; the reply, or why it failed.
    async fn post(&self, assistant: &str, text: &str, thread: &ThreadRef)
    -> Result<String, String>;
}

/// The real poster: `ask::daemon::post_to_thread` under the default root.
/// Test: `tests/plan_cli.rs` (`tick_with_nothing_due_posts_nothing`).
pub struct DaemonPoster {
    launcher: crate::ask::daemon::DaemonLauncher,
}

impl DaemonPoster {
    /// A poster that starts daemons from this executable.
    pub fn current_exe() -> Result<Self, PlanError> {
        let launcher = crate::ask::daemon::DaemonLauncher::current_exe()
            .map_err(|e| PlanError::Homes(e.to_string()))?;
        Ok(Self { launcher })
    }
}

#[async_trait::async_trait]
impl Poster for DaemonPoster {
    async fn post(
        &self,
        assistant: &str,
        text: &str,
        thread: &ThreadRef,
    ) -> Result<String, String> {
        crate::ask::daemon::post_to_thread(None, assistant, text, thread, &self.launcher)
            .await
            .map_err(|e| e.to_string())
    }
}

/// One slot a tick posted.
/// Test: `super::tests::tick_tests::a_failed_run_is_recorded_and_reported_once`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunOutcome {
    pub id: String,
    pub assistant: String,
    pub slot: DateTime<Utc>,
    pub key: String,
    pub thread: String,
    pub state: RunState,
    pub error: Option<String>,
}

impl RunOutcome {
    /// One text line for `ta plan tick` and `ta plan run`.
    pub fn line(&self) -> String {
        let slot = self.slot.to_rfc3339_opts(SecondsFormat::Secs, true);
        match &self.error {
            Some(e) => format!(
                "plan {} ({}) slot {slot}: failed: {e}",
                self.id, self.assistant
            ),
            None => format!("plan {} ({}) slot {slot}: done", self.id, self.assistant),
        }
    }
}

/// What a tick over several homes produced.
#[derive(Debug, Default, Serialize)]
pub struct TickReport {
    pub runs: Vec<RunOutcome>,
    /// One line per home whose store could not be used; the others still ran.
    pub errors: Vec<String>,
}

/// A claimed slot, ready to post.
struct Claim {
    plan: Plan,
    slot: DateTime<Utc>,
    key: String,
    thread: String,
}

/// The thread key of `id`'s `slot`.
/// Test: `super::tests::tick_tests::a_due_plan_posts_once_per_slot`.
pub fn slot_key(id: &str, slot: DateTime<Utc>) -> String {
    format!("plan_{id}@{}", slot.timestamp())
}

/// The turn text for a claim: a header naming the plan and slot, then the
/// instruction. Stable per slot, as the repeated-key rule requires.
fn turn_text(plan: &Plan, slot: DateTime<Utc>) -> String {
    let local = super::rule::parse_zone(&plan.tz)
        .map(|tz| {
            slot.with_timezone(&tz)
                .to_rfc3339_opts(SecondsFormat::Secs, false)
        })
        .unwrap_or_else(|_| slot.to_rfc3339_opts(SecondsFormat::Secs, true));
    format!(
        "Scheduled plan \"{}\" ({}), run for {local}.\n\n{}",
        plan.title, plan.id, plan.instruction
    )
}

/// The claims in `fold` at `now`, and the `fired` records that take them.
fn claims_in(fold: &PlanFold, now: DateTime<Utc>) -> (Vec<Claim>, Vec<PlanRecord>) {
    let mut claims = Vec::new();
    let mut records = Vec::new();
    for plan in fold.live() {
        // A slot fired long ago and never settled: post it again under its key.
        if plan.last_state == Some(RunState::Running)
            && plan.fired_at.is_some_and(|at| now - at > RETRY_AFTER)
            && let (Some(slot), Some(thread)) = (plan.last_slot, plan.last_thread.clone())
        {
            claims.push(Claim {
                plan: plan.clone(),
                slot,
                key: slot_key(&plan.id, slot),
                thread,
            });
        }
        // #12837: the missed-run rule picks the slot, or skips the gap.
        let (slot, skipped, next) = match decide(plan, now) {
            Decision::Wait => continue,
            Decision::Skip { count, next_run } => {
                records.push(PlanRecord::Skipped {
                    v: PLAN_RECORD_VERSION,
                    id: plan.id.clone(),
                    at: now,
                    count,
                    next_run,
                });
                continue;
            }
            Decision::Fire {
                slot,
                skipped,
                next_run,
            } => (slot, skipped, next_run),
        };
        let key = slot_key(&plan.id, slot);
        let thread = crate::ask::threads::thread_id(Origin::Task, &key);
        records.push(PlanRecord::Fired {
            v: PLAN_RECORD_VERSION,
            id: plan.id.clone(),
            at: now,
            slot,
            key: key.clone(),
            thread: thread.clone(),
            next_run: next,
            skipped,
        });
        claims.push(Claim {
            plan: plan.clone(),
            slot,
            key,
            thread,
        });
    }
    (claims, records)
}

/// Claim, post and settle every due slot in one store at `now`.
///
/// What: see the module doc. The lock is held only while claiming and while
/// appending each `settled` record, never during a post.
/// Test: `super::tests::tick_tests::a_due_plan_posts_once_per_slot`,
/// `super::tests::tick_tests::a_slot_fired_but_never_settled_is_posted_again_with_its_key`.
pub async fn tick_store(
    store: &PlanStore,
    poster: &dyn Poster,
    now: DateTime<Utc>,
) -> Result<Vec<RunOutcome>, PlanError> {
    if !store.path().exists() {
        return Ok(Vec::new());
    }
    let mut claims = Vec::new();
    store
        .apply_many(|fold| {
            let (found, records) = claims_in(fold, now);
            claims = found;
            Ok(records)
        })
        .await?;
    let mut outcomes = Vec::new();
    for claim in claims {
        let thread_ref = ThreadRef {
            origin: Origin::Task,
            key: claim.key.clone(),
        };
        let text = turn_text(&claim.plan, claim.slot);
        let result = poster.post(&claim.plan.assistant, &text, &thread_ref).await;
        let (state, error) = match result {
            Ok(_) => (RunState::Done, None),
            Err(e) => (RunState::Failed, Some(e)),
        };
        store
            .apply_many(|_| {
                Ok(vec![PlanRecord::Settled {
                    v: PLAN_RECORD_VERSION,
                    id: claim.plan.id.clone(),
                    at: Utc::now(),
                    slot: claim.slot,
                    state,
                    error: error.clone(),
                }])
            })
            .await?;
        outcomes.push(RunOutcome {
            id: claim.plan.id,
            assistant: claim.plan.assistant,
            slot: claim.slot,
            key: claim.key,
            thread: claim.thread,
            state,
            error,
        });
    }
    Ok(outcomes)
}

/// [`tick_store`] over every home; a home whose store fails is reported in
/// [`TickReport::errors`] and the others still run.
/// Test: `super::tests::run_tests::run_picks_up_a_plan_added_by_another_writer`.
pub async fn tick_homes(
    homes: &[AssistantHome],
    poster: &dyn Poster,
    now: DateTime<Utc>,
) -> TickReport {
    let mut report = TickReport::default();
    for home in homes {
        let store = PlanStore::for_home(home);
        match tick_store(&store, poster, now).await {
            Ok(runs) => report.runs.extend(runs),
            Err(e) => report.errors.push(format!("{}: {e}", home.id())),
        }
    }
    report
}

/// Every instance home under `root`.
/// Test: `tests/plan_cli.rs` — the whole file.
pub fn homes_under(root: &Path) -> Result<Vec<AssistantHome>, PlanError> {
    let ids = crate::assistants::list_instances(root)
        .map_err(|e| PlanError::Homes(format!("cannot read {}: {e}", root.display())))?;
    Ok(ids
        .into_iter()
        .map(|id| AssistantHome::under(root, id))
        .collect())
}
