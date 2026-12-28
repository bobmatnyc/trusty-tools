//! `ta plan tick`: post every due slot to its assistant once (#12836).
//!
//! Why: a due plan must reach its assistant exactly once per slot, even when
//! two ticks race or a tick dies between the post and its record.
//! What: [`tick_store`] claims, under one store lock, every due slot of an
//! active plan: it appends a `fired` record with the slot, the thread key
//! `plan_<id>@<slot_unix>` and the next run, so a second tick finds nothing
//! due. A slot fired more than [`RETRY_AFTER`] ago and never settled (a
//! crash) is claimed again with the same key; a younger one is in flight.
//! #12453 R5: the replay appends a fresh `fired` record for the same slot,
//! re-stamping the claim time, so a tick racing the replay finds it in
//! flight. Outside the lock each claim is posted to the assistant as one
//! thread turn (origin `task`); the threads repeated-key rule makes a re-post
//! of a key answer once. Each post ends in one `settled` record, `done` or
//! `failed`, so a failure is reported by the tick that ran it and never again.
//! #13876: before a claimed slot is settled `failed`, `turn_finished` reads
//! the daemon's thread file; a turn the daemon finished is settled `done`.
//! #12837: which due slot runs, and which are skipped, is
//! [`super::catchup::decide`]. #12453: a plan deleted or paused after its
//! claim is not posted; see [`tick_store_hooked`]. #12797: after a home's
//! slots, [`Poster::notify_finished`] posts one turn per newly finished
//! keyed handoff (`crate::handoff::notify`); the tick holds no client that
//! dispatches, cancels or sends.
//! Test: `super::tests::tick_tests`, `super::tests::late_reply_tests`;
//! `crate::handoff::tests::notify_tests` for the finished-handoff pass.

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serialize;

use super::PlanError;
use super::catchup::{Decision, decide};
use super::check_mail::{LiveMail, MailSource};
use super::check_slack::SlackSource;
use super::check_tick::{CheckPorts, LOOK_LIMIT, check_home, later, post_error};
use super::store::{
    PLAN_RECORD_VERSION, Plan, PlanFold, PlanRecord, PlanState, PlanStore, RunState,
};
use crate::ask::{Origin, ThreadRef, ThreadStore};
use crate::assistants::AssistantHome;
use crate::channels::accounts::ConfigAccountBinding;
use crate::handoff::architect_answers::post_live;
use crate::handoff::notify::{FinishPoster, NotifyPass, TcFinishReader, notify_home};

/// How long a fired, unsettled slot is taken to be in flight before a tick
/// posts it again (a racing tick must not post it a second time).
/// Test: `super::tests::tick_tests::a_slot_fired_but_never_settled_is_posted_again_with_its_key`,
/// `super::tests::tick_tests::two_ticks_replaying_one_unsettled_slot_post_it_once`.
pub const RETRY_AFTER: chrono::TimeDelta = chrono::TimeDelta::minutes(10);

/// The error a slot is settled with when the next slot fires first.
/// Test: `super::tests::tick_tests::an_unsettled_slot_is_failed_and_counted_when_the_next_slot_fires`.
pub const NOT_SETTLED: &str = "not settled before the next slot fired";

/// The error a claimed slot is settled with when its plan was deleted or
/// paused before the post (#12453).
/// Test: `super::tests::tick_tests::a_plan_paused_after_its_claim_is_not_posted_and_resumes_at_the_next_slot`.
pub const CANCELLED: &str = "plan deleted or paused after its claim; not posted";

/// The error prefix a claimed slot is settled with when the pre-post
/// re-read of the store fails (#12453).
/// Test: `super::tests::tick_tests::a_failed_recheck_posts_nothing_and_leaves_the_slot_for_retry`.
pub const RECHECK_FAILED: &str = "could not re-check the plan before its post";

/// The longest one plan post may take: the ask daemon's start budget, its
/// 120 s turn budget, and a margin. A post past it is settled `failed`, unless
/// the daemon had finished its turn by then (#13876).
/// Test: `super::tests::tick_tests::a_post_past_the_limit_is_settled_failed`,
/// `super::tests::late_reply_tests::a_turn_finished_in_the_daemon_is_settled_done_without_its_reply`.
pub const POST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(150);

/// Posts one thread turn to an assistant.
///
/// Why: the tick is tested with a fake; the real poster starts the
/// assistant's ask daemon.
#[async_trait::async_trait]
pub trait Poster: Send + Sync {
    /// Post `text` to `assistant` in `thread`; the reply, or why it failed.
    async fn post(&self, assistant: &str, text: &str, thread: &ThreadRef)
    -> Result<String, String>;

    /// Post one turn per newly finished keyed handoff of `home`, after its
    /// plan slots. Nothing by default; [`DaemonPoster`] runs
    /// [`notify_home`] (#12797).
    /// Test: `crate::handoff::tests::notify_tests::the_tick_posts_a_finished_handoff_after_the_plan_slots`.
    async fn notify_finished(&self, _home: &AssistantHome) -> NotifyPass {
        NotifyPass::default()
    }

    /// What plans with a check need (#12800); a poster without it runs none.
    /// Test: `super::tests::check_tick_tests::one_turn_carries_only_the_new_items_as_data`.
    fn checks(&self) -> Option<&dyn CheckPorts> {
        None
    }
}

/// The real poster: `ask::daemon::post_to_thread` under the default root.
/// #12797: it also holds the finish reader, a tcode socket path; no client
/// that dispatches, cancels or sends.
/// Test: `tests/plan_cli.rs` (`tick_with_nothing_due_posts_nothing`),
/// `crate::handoff::tests::notify_tests::the_tick_path_holds_no_send_route_and_no_credential`.
pub struct DaemonPoster {
    launcher: crate::ask::daemon::DaemonLauncher,
    finish: TcFinishReader,
}

impl DaemonPoster {
    /// A poster that starts daemons from this executable.
    pub fn current_exe() -> Result<Self, PlanError> {
        let launcher = crate::ask::daemon::DaemonLauncher::current_exe()
            .map_err(|e| PlanError::Homes(e.to_string()))?;
        Ok(Self {
            launcher,
            finish: TcFinishReader::shared(),
        })
    }

    /// Post `text` to `assistant` in `thread` as `origin`.
    async fn post_as(
        &self,
        assistant: &str,
        text: &str,
        thread: &ThreadRef,
        origin: crate::ask::AskOrigin,
    ) -> Result<String, String> {
        crate::ask::daemon::post_to_thread(None, assistant, text, thread, origin, &self.launcher)
            .await
            .map_err(|e| e.to_string())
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
        // #12453: a scheduled turn is not the owner's.
        self.post_as(assistant, text, thread, crate::ask::AskOrigin::Plan)
            .await
    }

    async fn notify_finished(&self, home: &AssistantHome) -> NotifyPass {
        let mut pass = notify_home(home, &self.finish, self).await;
        // #14492: the Architect's new answers; no model runs for them.
        let answers = post_live(home).await;
        pass.posted.extend(answers.posted);
        pass.errors.extend(answers.errors);
        pass
    }

    fn checks(&self) -> Option<&dyn CheckPorts> {
        Some(self)
    }
}

// #12800: the live mailbox, account list and check turn.
#[async_trait::async_trait]
impl CheckPorts for DaemonPoster {
    fn mail(&self) -> &dyn MailSource {
        &LiveMail
    }

    fn account_ok(&self, home: &AssistantHome, account: &str) -> Result<(), String> {
        super::check_account::usable(home, &ConfigAccountBinding::for_home(home), account)
    }

    async fn slack(&self, home: &AssistantHome) -> Result<Box<dyn SlackSource>, String> {
        super::check_slack_live::connect(home).await
    }

    async fn post_check(
        &self,
        assistant: &str,
        text: &str,
        thread: &ThreadRef,
    ) -> Result<String, String> {
        let origin = crate::ask::AskOrigin::Check;
        crate::ask::daemon::post_to_thread(None, assistant, text, thread, origin, &self.launcher)
            .await
            .map_err(|e| post_error(&e))
    }
}

#[async_trait::async_trait]
impl FinishPoster for DaemonPoster {
    async fn post_finished(
        &self,
        assistant: &str,
        text: &str,
        thread: &ThreadRef,
    ) -> Result<String, String> {
        // #12797: a finished handoff's turn is not the owner's and reads only.
        let origin = crate::ask::AskOrigin::HandoffFinished;
        let post = self.post_as(assistant, text, thread, origin);
        tokio::time::timeout(POST_TIMEOUT, post)
            .await
            .unwrap_or_else(|_| Err(format!("no reply within {} s", POST_TIMEOUT.as_secs())))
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
    /// #12797: one line per finished handoff whose turn was posted.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub handoffs: Vec<String>,
    /// #12797: one line per finished handoff left for the next tick.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub handoff_errors: Vec<String>,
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
    format!(
        "Scheduled plan \"{}\" ({}), run for {}.\n\n{}",
        plan.title,
        plan.id,
        slot_local(plan, slot),
        plan.instruction
    )
}

/// `slot` in `plan`'s zone, or in UTC when the zone does not parse.
pub(super) fn slot_local(plan: &Plan, slot: DateTime<Utc>) -> String {
    super::rule::parse_zone(&plan.tz)
        .map(|tz| {
            slot.with_timezone(&tz)
                .to_rfc3339_opts(SecondsFormat::Secs, false)
        })
        .unwrap_or_else(|_| slot.to_rfc3339_opts(SecondsFormat::Secs, true))
}

/// Whether the daemon finished the turn of `plan`'s `slot` (#13876).
///
/// Why: a tick can lose the reply of a finished turn (its limit, a lost
/// daemon, a kill); the thread file beside the plan store is the daemon's own
/// record of how the turn ended, and reading it needs no daemon.
/// What: [`ThreadStore::is_answered`] for the slot's key and text. A file that
/// cannot be read is logged and is `false`: an unknown end is never a success.
/// Test: `super::tests::late_reply_tests` — the whole module.
fn turn_finished(store: &PlanStore, plan: &Plan, slot: DateTime<Utc>) -> bool {
    let Some(stores) = store.path().parent() else {
        return false;
    };
    let thread = ThreadRef {
        origin: Origin::Task,
        key: slot_key(&plan.id, slot),
    };
    ThreadStore::in_stores(stores, &plan.assistant)
        .is_answered(&thread, &turn_text(plan, slot))
        .unwrap_or_else(|e| {
            tracing::warn!(plan = %plan.id, %slot, error = %e, "plan: thread file unreadable");
            false
        })
}

/// The claims in `fold`, read from `store`, at `now`, and the `fired` records
/// that take them.
fn claims_in(
    store: &PlanStore,
    fold: &PlanFold,
    now: DateTime<Utc>,
) -> (Vec<Claim>, Vec<PlanRecord>) {
    let mut claims = Vec::new();
    let mut records = Vec::new();
    // #12800: a plan with a check is `check_tick`'s; it never posts here.
    for plan in fold.live().filter(|p| p.check.is_none()) {
        let pending = match plan.last_state {
            Some(RunState::Running) => plan.last_slot.zip(plan.last_thread.clone()),
            _ => None,
        };
        let decision = decide(plan, now);
        // #12836 critic fix 1: a newer slot fires while an older one is
        // unsettled. The older one is recorded failed and counted as a miss,
        // so its late result can never be dropped silently.
        let superseded = matches!(decision, Decision::Fire { .. });
        let mut abandoned = false;
        if let Some((slot, thread)) = pending {
            if superseded {
                // #13876: a turn the daemon finished is `done` and no miss.
                abandoned = !turn_finished(store, plan, slot);
                let (state, error) = match abandoned {
                    true => (RunState::Failed, Some(NOT_SETTLED.to_string())),
                    false => (RunState::Done, None),
                };
                records.push(PlanRecord::Settled {
                    v: PLAN_RECORD_VERSION,
                    id: plan.id.clone(),
                    at: now,
                    slot,
                    state,
                    error,
                    check: None,
                });
            } else if plan.fired_at.is_some_and(|at| now - at > RETRY_AFTER) {
                // Fired long ago and never settled: post it again under its key.
                // #12453 R5: re-stamp the claim first, so a tick racing this
                // replay finds the slot in flight and does not post it too.
                let key = slot_key(&plan.id, slot);
                records.push(PlanRecord::Fired {
                    v: PLAN_RECORD_VERSION,
                    id: plan.id.clone(),
                    at: now,
                    slot,
                    key: key.clone(),
                    thread: thread.clone(),
                    next_run: plan.next_run,
                    skipped: 0,
                    batch: None,
                    check_run: None,
                });
                claims.push(Claim {
                    plan: plan.clone(),
                    slot,
                    key,
                    thread,
                });
            }
        }
        // #12837: the missed-run rule picks the slot, or skips the gap.
        let (slot, skipped, next) = match decision {
            Decision::Wait => continue,
            Decision::Skip { count, next_run } => {
                records.push(PlanRecord::Skipped {
                    v: PLAN_RECORD_VERSION,
                    id: plan.id.clone(),
                    at: now,
                    count,
                    next_run,
                    check_run: None,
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
            skipped: skipped.saturating_add(u32::from(abandoned)),
            batch: None,
            check_run: None,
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
    tick_store_within(store, poster, now, POST_TIMEOUT).await
}

/// [`tick_store`] with each post bounded by `limit` (#12836 critic fix 2).
/// Test: `super::tests::tick_tests::a_post_past_the_limit_is_settled_failed`.
pub(crate) async fn tick_store_within(
    store: &PlanStore,
    poster: &dyn Poster,
    now: DateTime<Utc>,
    limit: std::time::Duration,
) -> Result<Vec<RunOutcome>, PlanError> {
    tick_store_hooked(store, poster, now, limit, &|_: &str| {}).await
}

/// [`tick_store_within`] that calls `before_check` with each claim's plan id
/// after the claim and before its re-check.
///
/// Why: a `ta plan delete` or `ta plan pause` can land between the claim and
/// the post, and a turn for a plan the owner just cancelled must not run
/// (#12453 R5). `before_check` is the test seam for that window.
/// What: claims under one lock (`claims_in`). Then, per claim, re-reads the
/// store through [`PlanStore::fold`]. A plan now deleted or paused is not
/// posted; its slot is settled `failed` with [`CANCELLED`], so neither the
/// [`RETRY_AFTER`] replay nor a restart posts it, and no run is reported.
/// A re-read that fails is not posted either: the slot is settled `failed`
/// like a failed post, and if that write fails too the error is returned and
/// the slot stays `running` for the replay, which re-checks again. Other
/// claims post as before. #13876: each of these settles the slot `done`
/// instead when `turn_finished` finds the daemon's finished turn.
/// Test: `super::tests::tick_tests::a_plan_deleted_after_its_claim_is_not_posted`,
/// `super::tests::tick_tests::a_plan_paused_after_its_claim_is_not_posted_and_resumes_at_the_next_slot`,
/// `super::tests::tick_tests::a_failed_recheck_posts_nothing_and_leaves_the_slot_for_retry`.
pub(crate) async fn tick_store_hooked(
    store: &PlanStore,
    poster: &dyn Poster,
    now: DateTime<Utc>,
    limit: std::time::Duration,
    before_check: &(dyn Fn(&str) + Sync),
) -> Result<Vec<RunOutcome>, PlanError> {
    let mut outcomes = Vec::new();
    tick_store_into(store, poster, now, limit, before_check, &mut outcomes).await?;
    Ok(outcomes)
}

/// [`tick_store_hooked`] that adds each run to `outcomes` as it settles.
///
/// Why: a caller that drops this future must still know every settled run
/// (#14492).
/// What: no await stands between the append of a `settled` record and the
/// push of its run, so a drop at any await loses no settled run. The runs
/// settled before an error are in `outcomes` too.
/// Test: `super::tests::run_tests::a_stop_during_a_later_post_keeps_the_line_of_a_settled_plan`.
async fn tick_store_into(
    store: &PlanStore,
    poster: &dyn Poster,
    now: DateTime<Utc>,
    limit: std::time::Duration,
    before_check: &(dyn Fn(&str) + Sync),
    outcomes: &mut Vec<RunOutcome>,
) -> Result<(), PlanError> {
    if !store.path().exists() {
        return Ok(());
    }
    let mut claims = Vec::new();
    store
        .apply_many(|fold| {
            let (found, records) = claims_in(store, fold, now);
            claims = found;
            Ok(records)
        })
        .await?;
    for claim in claims {
        before_check(&claim.plan.id);
        // #12453: re-read the plan between claim and post; a delete or pause
        // that landed in between cancels the turn, and a failed read posts nothing.
        let result = match still_wanted(store, &claim.plan.id).await {
            Ok(true) => {
                let thread_ref = ThreadRef {
                    origin: Origin::Task,
                    key: claim.key.clone(),
                };
                let text = turn_text(&claim.plan, claim.slot);
                let post = poster.post(&claim.plan.assistant, &text, &thread_ref);
                tokio::time::timeout(limit, post)
                    .await
                    .unwrap_or_else(|_| Err(format!("no reply within {} s", limit.as_secs_f32())))
                    .map(drop)
            }
            // #13876: a replay of a turn that finished before the pause.
            Ok(false) if turn_finished(store, &claim.plan, claim.slot) => Ok(()),
            Ok(false) => {
                tracing::info!(plan = %claim.plan.id, slot = %claim.slot, "plan: {CANCELLED}");
                settle(store, &claim, RunState::Failed, Some(CANCELLED.to_string())).await?;
                continue;
            }
            Err(e) => Err(format!("{RECHECK_FAILED}: {e}")),
        };
        let (state, error) = match result {
            Ok(()) => (RunState::Done, None),
            // #13876: no reply reached this tick, but the daemon finished the turn.
            Err(_) if turn_finished(store, &claim.plan, claim.slot) => (RunState::Done, None),
            Err(e) => (RunState::Failed, Some(e)),
        };
        settle(store, &claim, state, error.clone()).await?;
        // #14492: no await between the settle and this push.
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
    Ok(())
}

/// Whether plan `id` may still post: present in a fresh read of the store,
/// not deleted and not paused. A read error is returned, never read as `true`.
async fn still_wanted(store: &PlanStore, id: &str) -> Result<bool, PlanError> {
    let fold = store.fold().await?;
    Ok(fold.get(id).is_some_and(|p| p.state != PlanState::Paused))
}

/// Append the one `settled` record that closes `claim`.
async fn settle(
    store: &PlanStore,
    claim: &Claim,
    state: RunState,
    error: Option<String>,
) -> Result<(), PlanError> {
    store
        .apply_many(|_| {
            Ok(vec![PlanRecord::Settled {
                v: PLAN_RECORD_VERSION,
                id: claim.plan.id.clone(),
                at: Utc::now(),
                slot: claim.slot,
                state,
                error,
                check: None,
            }])
        })
        .await?;
    Ok(())
}

/// One whole tick: [`tick_plans`], then [`tick_checks`], in one report.
/// Test: `super::tests::check_tick_tests::a_hanging_mail_service_fails_the_look_and_holds_nobody_up`.
pub async fn tick_homes(
    homes: &[AssistantHome],
    poster: &dyn Poster,
    now: DateTime<Utc>,
) -> TickReport {
    let since = tokio::time::Instant::now();
    let mut report = TickReport::default();
    let readable = tick_plans(homes, poster, now, &mut report).await;
    let runs = Mutex::new(Vec::new());
    let errors = tick_checks(&readable, poster, later(now, since), &runs).await;
    let runs = runs.into_inner().unwrap_or_else(PoisonError::into_inner);
    report.runs.extend(runs);
    report.errors.extend(errors);
    report
}

/// [`tick_store`] over every home; a home whose store fails is reported in
/// [`TickReport::errors`] and the others still run. #12797: then each
/// home's [`Poster::notify_finished`] pass, into [`TickReport::handoffs`]
/// and [`TickReport::handoff_errors`]. Returns the homes whose store
/// could be used, for [`tick_checks`]. #14492: `report` is the caller's and
/// each run is added as it settles, so a pass dropped midway keeps them.
/// Test: `super::tests::run_tests::run_picks_up_a_plan_added_by_another_writer`,
/// `super::tests::run_tests::a_stop_during_the_handoff_notices_keeps_the_line_of_a_settled_plan`,
/// `crate::handoff::tests::notify_tests::the_tick_posts_a_finished_handoff_after_the_plan_slots`.
pub(super) async fn tick_plans<'a>(
    homes: &'a [AssistantHome],
    poster: &dyn Poster,
    now: DateTime<Utc>,
    report: &mut TickReport,
) -> Vec<&'a AssistantHome> {
    let mut readable = Vec::new();
    for home in homes {
        let store = PlanStore::for_home(home);
        let runs = &mut report.runs;
        match tick_store_into(&store, poster, now, POST_TIMEOUT, &|_: &str| {}, runs).await {
            Ok(()) => readable.push(home),
            Err(e) => report.errors.push(format!("{}: {e}", home.id())),
        }
        // #12797: a finished handoff's turn, after the home's plan slots.
        let finished = poster.notify_finished(home).await;
        report.handoffs.extend(finished.posted);
        report.handoff_errors.extend(finished.errors);
    }
    readable
}

/// The due checks of `homes` (#12800), the homes side by side, so a slow
/// mailbox holds up no other assistant's check. It runs after [`tick_plans`],
/// so it holds up no ordinary plan either. #14492: `runs` is the caller's and
/// each run is added as it settles, so a pass dropped midway keeps them; the
/// errors are returned.
/// Test: `super::tests::check_tick_tests::a_hanging_mail_service_fails_the_look_and_holds_nobody_up`,
/// `super::tests::check_slack_tick_tests::a_stop_during_a_look_keeps_the_line_of_a_settled_check`.
pub(super) async fn tick_checks(
    homes: &[&AssistantHome],
    poster: &dyn Poster,
    now: DateTime<Utc>,
    runs: &Mutex<Vec<RunOutcome>>,
) -> Vec<String> {
    let mut errors = Vec::new();
    if let Some(ports) = poster.checks() {
        let mut passes = Vec::new();
        for home in homes {
            let limits = (LOOK_LIMIT, POST_TIMEOUT);
            passes.push(check_home(home, ports, now, limits, runs));
        }
        let passes = futures::future::join_all(passes).await;
        for (home, pass) in homes.iter().zip(passes) {
            if let Err(e) = pass {
                errors.push(format!("{}: {e}", home.id()));
            }
        }
    }
    errors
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
