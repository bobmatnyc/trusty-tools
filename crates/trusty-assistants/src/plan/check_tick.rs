//! The tick of plans with a check: look first, and post one turn only when
//! there is something new (#12800).
//!
//! Why: an ordinary tick posts every due slot. A check must cost nothing on a
//! quiet mailbox, and must never lose or repeat an item when a look, a turn or
//! the runner itself fails half way.
//! What: [`check_home`] claims each due check with a `fired` record, as
//! [`super::tick`] does, then for each claim:
//! 1. refuses a stopped assistant, an unknown source and an account the home
//!    may not check ([`super::check_account`]), before any mail call;
//! 2. looks ([`super::check_mail::look`]) within [`LOOK_LIMIT`]; a Slack
//!    check has its own home rule, look and limit (`super::check_slack_tick`),
//!    and records the start of each newly listed channel before it reads one;
//! 3. nothing new, or only list and promotional mail: settles the slot `done`; no thread, no post;
//! 4. new items: writes a second `fired` record holding the batch, posts one
//!    turn, and settles.
//!
//! The mailbox position moves only with a `done` record. A failure is
//! recorded with its reason and the next slot looks from the old position. A
//! slot left unsettled by a crash is taken up again after
//! [`RETRY_AFTER`]: a turn the daemon finished is settled from the recorded
//! batch and not posted again; an unfinished one is posted again with its
//! stored text under its key.
//! Test: `super::tests::check_tick_tests`, `super::tests::check_slack_tick_tests`.

use std::collections::BTreeSet;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};

use super::PlanError;
use super::catchup::{Decision, decide};
use super::check::{CheckNote, CheckSource, CheckSpec};
use super::check_mail::{MailItem, MailSource, look, start_of};
use super::check_slack::SlackSource;
use super::store::{
    ONE_ACCOUNT, PLAN_RECORD_VERSION, Plan, PlanFold, PlanRecord, PlanState, PlanStore, RunState,
};
use super::tick::{
    CANCELLED, NOT_SETTLED, POST_TIMEOUT, Poster, RETRY_AFTER, RunOutcome, TickReport, slot_key,
    slot_local, tick_plans,
};
use super::{check_slack_home, check_slack_tick};
use crate::ask::daemon::AskDaemonError;
use crate::ask::threads::{TurnState, thread_id};
use crate::ask::{Origin, ThreadRef, ThreadStore};
use crate::assistants::AssistantHome;
use crate::channels::mail_poll::turn_text::{MailEvent, mail_event_block};

/// The longest one look may take, all its calls together.
/// Test: `super::tests::check_tick_tests::a_hanging_mail_service_fails_the_look_and_holds_nobody_up`.
pub const LOOK_LIMIT: Duration = Duration::from_secs(30);

/// The error of a check whose source this build cannot read.
const UNKNOWN_SOURCE: &str = "this build cannot check that source";

/// The error of a slot whose thread file cannot be read. The parse error is
/// left out: it can quote the file, which holds mail.
const THREAD_UNREADABLE: &str = "the thread file of this slot could not be read";

/// The error of a slot whose thread exists and whose items were not recorded.
const NO_BATCH: &str = "the thread of this slot has no recorded items";

/// What a check needs from outside: the mailbox, the account list and the
/// assistant. `super::check_live::LiveChecks` is the real one. It is passed in
/// beside the [`Poster`], which has no way to it.
#[async_trait]
pub trait CheckPorts: Send + Sync {
    /// The mailbox reader.
    fn mail(&self) -> &dyn MailSource;

    /// Whether `home` may read `account` now, or why not.
    fn account_ok(&self, home: &AssistantHome, account: &str) -> Result<(), String>;

    /// `home`'s Slack connection for one look, or why there is none. The
    /// caller has checked that the home may have one.
    async fn slack(&self, _home: &AssistantHome) -> Result<Box<dyn SlackSource>, String> {
        Err(UNKNOWN_SOURCE.to_string())
    }

    /// Post `text` as one check turn; the reply, or a reason that holds no
    /// text of the turn.
    async fn post_check(
        &self,
        assistant: &str,
        text: &str,
        thread: &ThreadRef,
    ) -> Result<String, String>;
}

/// The recorded reason for a failed post.
///
/// Why: the text of a failed ask can quote its request, and a reason is
/// printed by the runner, so mail could reach its log. The thread file, which
/// only the owner can read, keeps the full text.
/// Test: `super::tests::check_tick_tests::a_failed_turn_reason_never_quotes_the_turn`.
pub(super) fn post_error(error: &AskDaemonError) -> String {
    match error {
        AskDaemonError::Stopped(_)
        | AskDaemonError::UnknownInstance { .. }
        | AskDaemonError::StartTimeout { .. }
        | AskDaemonError::Unreachable { .. }
        | AskDaemonError::ProtocolMismatch { .. }
        | AskDaemonError::Disconnected => error.to_string(),
        AskDaemonError::Ask(_) => {
            "the assistant's turn failed; the thread of this slot holds the error".to_string()
        }
        _ => "the ask daemon could not run the turn; its log says why".to_string(),
    }
}

/// `now` plus the whole seconds since `since`: the claim time of work that
/// starts some way into a tick.
fn later(now: DateTime<Utc>, since: tokio::time::Instant) -> DateTime<Utc> {
    now + TimeDelta::seconds(i64::try_from(since.elapsed().as_secs()).unwrap_or(0))
}

/// One whole tick: [`tick_plans`], then [`tick_checks`], in one report.
/// Test: `super::tests::check_tick_tests::a_hanging_mail_service_fails_the_look_and_holds_nobody_up`.
pub async fn tick_all(
    homes: &[AssistantHome],
    poster: &dyn Poster,
    ports: &dyn CheckPorts,
    now: DateTime<Utc>,
) -> TickReport {
    let since = tokio::time::Instant::now();
    let mut report = TickReport::default();
    let readable = tick_plans(homes, poster, now, &mut report).await;
    let runs = Mutex::new(Vec::new());
    let errors = tick_checks(&readable, Some(ports), later(now, since), &runs).await;
    let runs = runs.into_inner().unwrap_or_else(PoisonError::into_inner);
    report.runs.extend(runs);
    report.errors.extend(errors);
    report
}

/// The due checks of `homes` (#12800), the homes side by side, so a slow
/// mailbox holds up no other assistant's check. It runs after [`tick_plans`],
/// so it holds up no ordinary plan either. Without `ports` no check runs.
/// #14492: `runs` is the caller's and each run is added as it settles, so a
/// pass dropped midway keeps them; the errors are returned.
/// Test: `super::tests::check_tick_tests::a_hanging_mail_service_fails_the_look_and_holds_nobody_up`,
/// `super::tests::check_slack_tick_tests::a_stop_during_a_look_keeps_the_line_of_a_settled_check`.
pub(super) async fn tick_checks(
    homes: &[&AssistantHome],
    ports: Option<&dyn CheckPorts>,
    now: DateTime<Utc>,
    runs: &Mutex<Vec<RunOutcome>>,
) -> Vec<String> {
    let mut errors = Vec::new();
    if let Some(ports) = ports {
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

/// What the checks of one home run with.
struct Pass<'a> {
    home: &'a AssistantHome,
    ports: &'a dyn CheckPorts,
    store: PlanStore,
    threads: ThreadStore,
    /// The mail checks of this home read more than one account; none may look.
    mixed: bool,
    look_limit: Duration,
    post_limit: Duration,
}

/// Run every due check of `home` at `now`, one after the other.
///
/// What: see the module doc. The runs added to `runs` are the posted and the
/// failed ones; a look that found nothing is in the store only. No await
/// stands between the `settled` record of a run and its push, so a caller that
/// drops this future still has every settled run (#14492).
/// Test: `super::tests::check_tick_tests` — the whole module;
/// `super::tests::check_slack_tick_tests::a_stop_during_a_look_keeps_the_line_of_a_settled_check`.
async fn check_home(
    home: &AssistantHome,
    ports: &dyn CheckPorts,
    now: DateTime<Utc>,
    (look_limit, post_limit): (Duration, Duration),
    runs: &Mutex<Vec<RunOutcome>>,
) -> Result<(), PlanError> {
    let since = tokio::time::Instant::now();
    let mut pass = Pass {
        home,
        ports,
        store: PlanStore::for_home(home),
        threads: ThreadStore::for_home(home),
        mixed: false,
        look_limit,
        post_limit,
    };
    let known = pass.store.fold().await?;
    if !known.live().any(|p| p.check.is_some()) {
        return Ok(());
    }
    let mut claimed = Vec::new();
    let fold = pass
        .store
        .apply_many(|fold| {
            let (slots, records) = claims_in(&pass.threads, fold, now);
            claimed = slots;
            Ok(records)
        })
        .await?;
    let accounts: BTreeSet<&str> = fold.mail_accounts().collect();
    pass.mixed = accounts.len() > 1;
    for (id, slot) in claimed {
        if let Some(plan) = fold.get(&id) {
            let run = pass.run_slot(plan, slot, later(now, since)).await?;
            let mut runs = runs.lock().unwrap_or_else(PoisonError::into_inner);
            runs.extend(run);
        }
    }
    Ok(())
}

/// The check slots to run at `now`, and the records that take them.
///
/// What: a due slot is claimed, but not while the last one is `running` for
/// [`RETRY_AFTER`] or less: its turn may still report the same mail. One
/// `running` for longer is claimed again; when the next slot is due by then,
/// the old one is settled first, `done` when its turn was finished.
/// Test: `super::tests::check_tick_tests::a_running_slot_holds_the_next_one_back`.
fn claims_in(
    threads: &ThreadStore,
    fold: &PlanFold,
    now: DateTime<Utc>,
) -> (Vec<(String, DateTime<Utc>)>, Vec<PlanRecord>) {
    let mut slots = Vec::new();
    let mut records = Vec::new();
    for plan in fold.live().filter(|p| p.check.is_some()) {
        let running = match plan.last_state {
            Some(RunState::Running) => plan.last_slot,
            _ => None,
        };
        let stale = plan.fired_at.is_none_or(|at| now - at > RETRY_AFTER);
        if running.is_some() && !stale {
            continue;
        }
        // A check is neither a `once` nor a monitor plan, so nothing is
        // skipped: one look covers the whole gap.
        let Decision::Fire {
            slot,
            skipped,
            next_run,
        } = decide(plan, now)
        else {
            if let Some(slot) = running {
                records.push(fired(plan, slot, now, plan.next_run, 0, None));
                slots.push((plan.id.clone(), slot));
            }
            continue;
        };
        let mut abandoned = 0;
        if let Some(old) = running {
            let batch = plan.check_state.as_ref().and_then(|c| c.batch.clone());
            let end = match (stored_turn(threads, &thread_ref(plan, old)), batch) {
                (Ok(Stored::Done), Some(note)) => End::Done(note),
                _ => End::Failed(NOT_SETTLED.to_string()),
            };
            abandoned = u32::from(matches!(end, End::Failed(_)));
            records.push(settled(plan, old, now, &end));
        }
        let skipped = skipped.saturating_add(abandoned);
        records.push(fired(plan, slot, now, next_run, skipped, None));
        slots.push((plan.id.clone(), slot));
    }
    (slots, records)
}

/// How a claimed slot ended.
enum End {
    /// Looked, and reported whatever was new.
    Done(CheckNote),
    /// Failed for this reason; the position stays.
    Failed(String),
    /// The plan was paused or deleted after its claim; nothing ran.
    Cancelled,
}

/// What the thread file of a slot holds.
enum Stored {
    Nothing,
    /// A turn with this text that has no answer.
    Unfinished(String),
    Done,
}

impl Pass<'_> {
    /// Run the claimed `slot` of `plan` and settle it.
    ///
    /// What: another runner may have taken the slot over meanwhile. It is then
    /// that runner's to settle, so this one writes nothing and reports nothing.
    /// Test: `super::tests::check_tick_tests::a_runner_that_lost_its_claim_settles_nothing`.
    async fn run_slot(
        &self,
        plan: &Plan,
        slot: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<Option<RunOutcome>, PlanError> {
        let thread = thread_ref(plan, slot);
        let mut claim = plan.fired_at;
        let end = self.end_of(plan, slot, &thread, now, &mut claim).await?;
        let record = settled(plan, slot, now, &end);
        let mut mine = false;
        self.store
            .apply_many(|fold| {
                mine = held(fold, &plan.id, slot, claim).is_some();
                Ok(mine.then_some(record).into_iter().collect())
            })
            .await?;
        if !mine {
            return Ok(None);
        }
        let (state, error) = match end {
            End::Done(note) if note.items > 0 => (RunState::Done, None),
            End::Done(_) | End::Cancelled => return Ok(None),
            End::Failed(why) => (RunState::Failed, Some(why)),
        };
        Ok(Some(RunOutcome {
            id: plan.id.clone(),
            assistant: self.home.id().to_string(),
            slot,
            thread: thread_id(thread.origin, &thread.key),
            key: thread.key,
            state,
            error,
        }))
    }

    /// Look, post and wait for `slot`; only a store failure is an `Err`, and
    /// it leaves the slot `running` for a later tick. `claim` is the time of
    /// this runner's last `fired` record.
    async fn end_of(
        &self,
        plan: &Plan,
        slot: DateTime<Utc>,
        thread: &ThreadRef,
        now: DateTime<Utc>,
        claim: &mut Option<DateTime<Utc>>,
    ) -> Result<End, PlanError> {
        let failed = |why: &str| Ok(End::Failed(why.to_string()));
        let Some((spec, state)) = plan.check.as_ref().zip(plan.check_state.as_ref()) else {
            return Ok(End::Cancelled);
        };
        let Ok(stored) = stored_turn(&self.threads, thread) else {
            return failed(THREAD_UNREADABLE);
        };
        if let (Stored::Done, Some(note)) = (&stored, &state.batch) {
            return Ok(End::Done(note.clone()));
        }
        if plan.state != PlanState::Active {
            return Ok(End::Cancelled);
        }
        if let Some(why) = crate::lifecycle::refusal(self.home) {
            return failed(&why);
        }
        // Read again on every run: the owner may have changed the settings.
        let may = match spec.source {
            CheckSource::Email if self.mixed => Err(ONE_ACCOUNT.to_string()),
            CheckSource::Email => self.ports.account_ok(self.home, &spec.account),
            CheckSource::Slack => check_slack_home::allowed(self.home),
            CheckSource::Unknown => Err(UNKNOWN_SOURCE.to_string()),
        };
        if let Err(why) = may {
            return failed(&why);
        }
        let (text, note) = match (stored, &state.batch) {
            // The key keeps its first text, so a second look would not match.
            (Stored::Unfinished(text), Some(note)) => (text, note.clone()),
            (Stored::Nothing, _) => {
                let found = match spec.source {
                    CheckSource::Slack => self.look_at_slack(plan, slot, now, claim).await,
                    _ => self.look_at_mail(plan, spec, slot, now).await,
                };
                let (text, note) = match found {
                    Ok(found) => found,
                    Err(why) => return failed(&why),
                };
                if note.items == 0 {
                    return Ok(End::Done(note));
                }
                if !self.record_batch(plan, slot, &note, now, *claim).await? {
                    return Ok(End::Cancelled);
                }
                *claim = Some(now);
                (text, note)
            }
            _ => return failed(NO_BATCH),
        };
        // #12800: the home that holds this store, not the name in the record. A
        // renamed home keeps its plans, and another home may have the old name.
        let owner = self.home.id().as_str();
        let post = self.ports.post_check(owner, &text, thread);
        let why = match tokio::time::timeout(self.post_limit, post).await {
            Ok(Ok(_)) => return Ok(End::Done(note)),
            Ok(Err(why)) => why,
            Err(_) => format!("no reply within {} s", self.post_limit.as_secs_f32()),
        };
        // The reply was lost, but the daemon may have finished the turn. Only
        // a turn with this text: another runner's holds other mail.
        match self.threads.is_answered(thread, &text) {
            Ok(true) => Ok(End::Done(note)),
            _ => failed(&why),
        }
    }

    /// The turn text of the new mail and what to record once it is reported.
    async fn look_at_mail(
        &self,
        plan: &Plan,
        spec: &CheckSpec,
        slot: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<(String, CheckNote), String> {
        let state = plan.check_state.as_ref().ok_or(UNKNOWN_SOURCE)?;
        let from = start_of(&state.position, plan.resumed_at);
        let looking = look(self.ports.mail(), spec, &from, now);
        match tokio::time::timeout(self.look_limit, looking).await {
            Ok(found) => {
                let found = found?;
                Ok((turn_text(plan, spec, slot, &found.items), found.note))
            }
            Err(_) => Err(format!(
                "the mail service gave no answer in {} s",
                self.look_limit.as_secs_f32()
            )),
        }
    }

    /// The turn text of the new Slack messages and what to record once it is
    /// reported.
    ///
    /// Why: a channel is read from the look that first lists it. A failure
    /// after the list, or a runner that dies before the batch is recorded,
    /// must not move that start to the next look (#12800).
    /// What: the starts are recorded before any message is read. When they
    /// cannot be, the look fails with that reason and reads nothing.
    /// Test: `super::tests::check_slack_tick_tests::a_look_that_fails_after_the_list_loses_no_message_of_a_new_channel`,
    /// `super::tests::check_slack_tick_tests::a_start_that_cannot_be_recorded_fails_the_check_in_sight`.
    async fn look_at_slack(
        &self,
        plan: &Plan,
        slot: DateTime<Utc>,
        now: DateTime<Utc>,
        claim: &mut Option<DateTime<Utc>>,
    ) -> Result<(String, CheckNote), String> {
        let look = check_slack_tick::open(self.home, self.ports, plan, now).await?;
        if let Some(note) = look.first_listed(plan) {
            match self.record_batch(plan, slot, &note, now, *claim).await {
                Ok(true) => *claim = Some(now),
                // Not this runner's slot any more, so this is never recorded.
                Ok(false) => return Err(NOT_SETTLED.to_string()),
                Err(e) => {
                    return Err(format!(
                        "the start of a newly listed channel could not be recorded: {e}"
                    ));
                }
            }
        }
        look.read(plan, slot, now).await
    }

    /// Record what is about to be posted, or the channels a Slack look has
    /// just listed; false when the plan was deleted or claimed by another tick
    /// since the look began, and for a post also when it was paused.
    ///
    /// Why: after a crash between the post and its `settled` record, this
    /// batch is the only record of what the finished turn reported.
    async fn record_batch(
        &self,
        plan: &Plan,
        slot: DateTime<Utc>,
        note: &CheckNote,
        now: DateTime<Utc>,
        claim: Option<DateTime<Utc>>,
    ) -> Result<bool, PlanError> {
        let mut wanted = false;
        self.store
            .apply_many(|fold| {
                // #12800: a pause is no reason to lose the start of a channel.
                let Some(fresh) = held(fold, &plan.id, slot, claim)
                    .filter(|p| p.state == PlanState::Active || note.is_listing())
                else {
                    return Ok(Vec::new());
                };
                wanted = true;
                let batch = Some(note.clone());
                Ok(vec![fired(fresh, slot, now, fresh.next_run, 0, batch)])
            })
            .await?;
        Ok(wanted)
    }
}

/// Plan `id` while its `slot` is still running under the claim made at `claim`.
fn held<'a>(
    fold: &'a PlanFold,
    id: &str,
    slot: DateTime<Utc>,
    claim: Option<DateTime<Utc>>,
) -> Option<&'a Plan> {
    fold.get(id).filter(|p| {
        p.last_slot == Some(slot) && p.last_state == Some(RunState::Running) && p.fired_at == claim
    })
}

/// The thread of `plan`'s `slot`: an event thread, whose turns are read-only
/// whatever origin a request names.
fn thread_ref(plan: &Plan, slot: DateTime<Utc>) -> ThreadRef {
    ThreadRef {
        origin: Origin::Event,
        key: slot_key(&plan.id, slot),
    }
}

/// What `thread`'s file holds; an unreadable file is an error, never
/// [`Stored::Nothing`].
fn stored_turn(threads: &ThreadStore, thread: &ThreadRef) -> Result<Stored, &'static str> {
    let found = threads.load(thread).map_err(|_| THREAD_UNREADABLE)?;
    let last = found.and_then(|mut thread| thread.turns.pop());
    Ok(match last {
        None => Stored::Nothing,
        Some(turn) if turn.state == TurnState::Done && turn.reply.is_some() => Stored::Done,
        Some(turn) => Stored::Unfinished(turn.text),
    })
}

/// The `fired` record that claims `slot`, with the items it posts when known.
fn fired(
    plan: &Plan,
    slot: DateTime<Utc>,
    at: DateTime<Utc>,
    next_run: Option<DateTime<Utc>>,
    skipped: u32,
    batch: Option<CheckNote>,
) -> PlanRecord {
    let thread = thread_ref(plan, slot);
    PlanRecord::Fired {
        v: PLAN_RECORD_VERSION,
        id: plan.id.clone(),
        at,
        slot,
        thread: thread_id(thread.origin, &thread.key),
        key: thread.key,
        next_run,
        skipped,
        batch,
        check_run: None,
    }
}

/// The `settled` record of `slot`; only [`End::Done`] carries a position.
fn settled(plan: &Plan, slot: DateTime<Utc>, at: DateTime<Utc>, end: &End) -> PlanRecord {
    let (state, error, check) = match end {
        End::Done(note) => (RunState::Done, None, Some(note.clone())),
        End::Failed(why) => (RunState::Failed, Some(why.clone()), None),
        End::Cancelled => (RunState::Failed, Some(CANCELLED.to_string()), None),
    };
    PlanRecord::Settled {
        v: PLAN_RECORD_VERSION,
        id: plan.id.clone(),
        at,
        slot,
        state,
        error,
        check,
    }
}

/// The turn text: the owner's instruction first, then one marked data block
/// per new message ([`mail_event_block`]).
///
/// Why: the instruction is the owner's and the blocks are not; a sender's
/// text is one JSON string inside its block, so it cannot start a line above
/// the first block. No trailing newline: the engine trims the text it stores.
/// Test: `super::tests::check_tick_tests::one_turn_carries_only_the_new_items_as_data`.
fn turn_text(plan: &Plan, spec: &CheckSpec, slot: DateTime<Utc>, items: &[MailItem]) -> String {
    let mut text = format!(
        "Routine check \"{}\" ({}), run for {}.\n\nWhat the owner asked for:\n{}\n\n\
         New direct messages since the last check: {}. Each one follows as a data block with its \
         sender, subject and first words; no message body was read.\n",
        plan.title,
        plan.id,
        slot_local(plan, slot),
        plan.instruction,
        items.len(),
    );
    for item in items {
        text.push('\n');
        text.push_str(&mail_event_block(&MailEvent {
            account_label: &spec.account,
            message_id: &item.id,
            received_at: item.received_at,
            from: &item.from,
            subject: &item.subject,
            snippet: &item.snippet,
        }));
    }
    text.trim_end().to_string()
}
