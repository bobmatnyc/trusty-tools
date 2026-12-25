//! The tick of plans with a check: look first, and post one turn only when
//! there is something new (#12800).
//!
//! Why: an ordinary tick posts every due slot. A check must cost nothing on a
//! quiet mailbox, and must never lose or repeat an item when a look, a turn or
//! the runner itself fails half way.
//! What: [`check_home`] claims each due check with a `fired` record, as
//! [`super::tick`] does, then for each claim:
//! 1. refuses a stopped assistant, an unknown source and an account the home
//!    no longer lists, before any mail call;
//! 2. looks ([`super::check_mail::look`]) within [`LOOK_LIMIT`];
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
//! Test: `super::tests::check_tick_tests`.

use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};

use super::PlanError;
use super::catchup::{Decision, decide};
use super::check::{CheckNote, CheckSource, CheckSpec};
use super::check_mail::{MailItem, MailSource, look, start_of};
use super::store::{
    PLAN_RECORD_VERSION, Plan, PlanFold, PlanRecord, PlanState, PlanStore, RunState,
};
use super::tick::{CANCELLED, NOT_SETTLED, RETRY_AFTER, RunOutcome, slot_key, slot_local};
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
/// assistant. [`super::tick::DaemonPoster`] is the real one.
#[async_trait]
pub trait CheckPorts: Send + Sync {
    /// The mailbox reader.
    fn mail(&self) -> &dyn MailSource;

    /// Whether `home` may read `account` now, or why not.
    fn account_ok(&self, home: &AssistantHome, account: &str) -> Result<(), String>;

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
pub(super) fn later(now: DateTime<Utc>, since: tokio::time::Instant) -> DateTime<Utc> {
    now + TimeDelta::seconds(i64::try_from(since.elapsed().as_secs()).unwrap_or(0))
}

/// What the checks of one home run with.
struct Pass<'a> {
    home: &'a AssistantHome,
    ports: &'a dyn CheckPorts,
    store: PlanStore,
    threads: ThreadStore,
    look_limit: Duration,
    post_limit: Duration,
}

/// Run every due check of `home` at `now`, one after the other.
///
/// What: see the module doc. The runs returned are the posted and the failed
/// ones; a look that found nothing is in the store only.
/// Test: `super::tests::check_tick_tests` — the whole module.
pub(crate) async fn check_home(
    home: &AssistantHome,
    ports: &dyn CheckPorts,
    now: DateTime<Utc>,
    look_limit: Duration,
    post_limit: Duration,
) -> Result<Vec<RunOutcome>, PlanError> {
    let since = tokio::time::Instant::now();
    let pass = Pass {
        home,
        ports,
        store: PlanStore::for_home(home),
        threads: ThreadStore::for_home(home),
        look_limit,
        post_limit,
    };
    let known = pass.store.fold().await?;
    if !known.live().any(|p| p.check.is_some()) {
        return Ok(Vec::new());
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
    let mut runs = Vec::new();
    for (id, slot) in claimed {
        if let Some(plan) = fold.get(&id) {
            runs.extend(pass.run_slot(plan, slot, later(now, since)).await?);
        }
    }
    Ok(runs)
}

/// The check slots to run at `now`, and the records that take them.
///
/// What: the rules of `super::tick`'s claims. A due slot is claimed; one still
/// `running` when the next is due is settled first, `done` when its turn was
/// finished; one `running` for longer than [`RETRY_AFTER`] is claimed again.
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
        // A check is neither a `once` nor a monitor plan, so nothing is
        // skipped: one look covers the whole gap.
        let Decision::Fire {
            slot,
            skipped,
            next_run,
        } = decide(plan, now)
        else {
            if let Some(slot) = running
                && plan.fired_at.is_some_and(|at| now - at > RETRY_AFTER)
            {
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
    async fn run_slot(
        &self,
        plan: &Plan,
        slot: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<Option<RunOutcome>, PlanError> {
        let thread = thread_ref(plan, slot);
        let end = self.end_of(plan, slot, &thread, now).await?;
        let record = settled(plan, slot, now, &end);
        self.store.apply_many(|_| Ok(vec![record])).await?;
        let (state, error) = match end {
            End::Done(note) if note.items > 0 => (RunState::Done, None),
            End::Done(_) | End::Cancelled => return Ok(None),
            End::Failed(why) => (RunState::Failed, Some(why)),
        };
        Ok(Some(RunOutcome {
            id: plan.id.clone(),
            assistant: plan.assistant.clone(),
            slot,
            thread: thread_id(thread.origin, &thread.key),
            key: thread.key,
            state,
            error,
        }))
    }

    /// Look, post and wait for `slot`; only a store failure is an `Err`, and
    /// it leaves the slot `running` for a later tick.
    async fn end_of(
        &self,
        plan: &Plan,
        slot: DateTime<Utc>,
        thread: &ThreadRef,
        now: DateTime<Utc>,
    ) -> Result<End, PlanError> {
        let failed = |why: &str| Ok(End::Failed(why.to_string()));
        let Some((spec, held)) = plan.check.as_ref().zip(plan.check_state.as_ref()) else {
            return Ok(End::Cancelled);
        };
        let Ok(stored) = stored_turn(&self.threads, thread) else {
            return failed(THREAD_UNREADABLE);
        };
        if let (Stored::Done, Some(note)) = (&stored, &held.batch) {
            return Ok(End::Done(note.clone()));
        }
        if plan.state != PlanState::Active {
            return Ok(End::Cancelled);
        }
        if let Some(why) = crate::lifecycle::refusal(self.home) {
            return failed(&why);
        }
        if spec.source != CheckSource::Email {
            return failed(UNKNOWN_SOURCE);
        }
        // Read again on every run: the owner may have unlisted the account.
        if let Err(why) = self.ports.account_ok(self.home, &spec.account) {
            return failed(&why);
        }
        let (text, note) = match (stored, &held.batch) {
            // The key keeps its first text, so a second look would not match.
            (Stored::Unfinished(text), Some(note)) => (text, note.clone()),
            (Stored::Nothing, _) => {
                let from = start_of(&held.position, plan.resumed_at);
                let looking = look(self.ports.mail(), spec, &from, now);
                let found = match tokio::time::timeout(self.look_limit, looking).await {
                    Ok(Ok(found)) => found,
                    Ok(Err(why)) => return failed(&why),
                    Err(_) => {
                        let secs = self.look_limit.as_secs_f32();
                        return failed(&format!("the mail service gave no answer in {secs} s"));
                    }
                };
                if found.items.is_empty() {
                    return Ok(End::Done(found.note));
                }
                if !self.record_batch(plan, slot, &found.note, now).await? {
                    return Ok(End::Cancelled);
                }
                (turn_text(plan, spec, slot, &found.items), found.note)
            }
            _ => return failed(NO_BATCH),
        };
        let post = self.ports.post_check(&plan.assistant, &text, thread);
        let why = match tokio::time::timeout(self.post_limit, post).await {
            Ok(Ok(_)) => return Ok(End::Done(note)),
            Ok(Err(why)) => why,
            Err(_) => format!("no reply within {} s", self.post_limit.as_secs_f32()),
        };
        // The reply was lost, but the daemon may have finished the turn.
        match stored_turn(&self.threads, thread) {
            Ok(Stored::Done) => Ok(End::Done(note)),
            _ => failed(&why),
        }
    }

    /// Record what is about to be posted; false when the plan was paused,
    /// deleted or claimed by another tick since the look began.
    ///
    /// Why: after a crash between the post and its `settled` record, this
    /// batch is the only record of what the finished turn reported.
    async fn record_batch(
        &self,
        plan: &Plan,
        slot: DateTime<Utc>,
        note: &CheckNote,
        now: DateTime<Utc>,
    ) -> Result<bool, PlanError> {
        let mut wanted = false;
        self.store
            .apply_many(|fold| {
                let Some(fresh) = fold.get(&plan.id).filter(|p| {
                    p.state == PlanState::Active
                        && p.last_slot == Some(slot)
                        && p.last_state == Some(RunState::Running)
                }) else {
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
