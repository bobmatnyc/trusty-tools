//! The finished-handoff turn the `ta plan run` tick posts (#12797).
//!
//! Why: a keyed handoff to tc can run for hours, and the owner learns that it
//! finished only by asking. The runner's tick observes the finish and posts
//! one thread turn to the owning instance, through the daemon path a
//! scheduled plan already uses. It never dispatches, cancels or sends
//! anywhere else.
//! What:
//! - [`notify_home`] — one pass over one instance's handoff ledger. A key is a
//!   candidate when it is dispatched to tc, has no cancel recorded, is not
//!   resolved and has no `notified` row. Every other key is skipped with no
//!   read and no write. tm keeps one durable session per instance and reports
//!   no per-task end, so a tm key never reads as finished; the Architect
//!   reports no state. A proposed or declined key is only in the approvals
//!   ledger, which this pass does not read.
//! - #13619: a candidate with no `notify_intent` whose dispatch is more than
//!   [`NOTICE_MAX_AGE_HOURS`] old, or whose dispatch stamp does not parse,
//!   gets no target read and no turn. Under the ledger lock it gets a
//!   `notify_intent` whose text is [`SKIPPED_PREFIX`] and the reason, then a
//!   `notified` row, so no later tick reads it. The record shapes are
//!   unchanged, so older builds and the console read the ledger as before.
//! - Any other candidate with no `notify_intent`: its target state is read through a
//!   [`TargetReader`]. An unreadable or unfinished target is left alone (the
//!   next tick reads it again). A finished one gets a `notify_intent` row
//!   carrying the turn text, under the ledger lock; then one post through a
//!   [`FinishPoster`]; then a `notified` row.
//! - A candidate with a `notify_intent` and no `notified` row (a crash, or a
//!   failed post): the instance's thread file is read. A done turn with the
//!   recorded text gets `notified` with no post; otherwise the recorded text
//!   is posted again under the same thread key; #13619: a [`SKIPPED_PREFIX`]
//!   text is never posted, only recorded. The thread store answers a
//!   repeated key from its stored reply, so a key never gets a second turn.
//! - [`TcFinishReader`] — the runner's reader: tc `session.status` on the
//!   shared socket path. It holds a path only.
//!
//! The ledger lock is held while a row is checked and written, never during a
//! target read or a post.
//! Test: `super::tests::notify_tests` — the whole module.

use std::path::PathBuf;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::Target;
use super::ledger::{self, Ledger, LedgerEntry, LedgerRecord, Outcome};
use super::status::{LiveState, TargetReader, read_tc};
use crate::ask::threads::{Origin, ThreadRef, ThreadStore, TurnState};
use crate::assistants::AssistantHome;

/// The thread key of a finished turn is this prefix and the handoff key.
pub const THREAD_KEY_PREFIX: &str = "handoff_finished:";

/// The result text of a finished turn whose target recorded no output.
pub const NO_OUTPUT: &str = "(the target recorded no output)";

/// The oldest dispatch, in hours before the tick, that still gets a finished
/// turn.
///
/// Why: #13619 — with no limit the first tick after an install posted a
/// model turn for every handoff that had finished, days old included. 24 h
/// is the issue's proposed value, pending the owner's ruling; tcode's
/// default run deadline is 30 minutes, so a run ends well inside it.
pub const NOTICE_MAX_AGE_HOURS: i64 = 24;

/// #13619: the start of a `notify_intent` text that records a skipped turn
/// and its reason. A real turn text starts with `Handoff `, never this.
pub const SKIPPED_PREFIX: &str = "skipped: ";

/// Posts one finished-handoff turn to an instance.
///
/// Why: the pass is tested with a fake; the real poster is the plan
/// runner's `DaemonPoster`, which posts with the read-only
/// `AskOrigin::HandoffFinished`.
#[async_trait]
pub trait FinishPoster: Send + Sync {
    /// Post `text` to `assistant` in `thread`; the reply, or why it failed.
    async fn post_finished(
        &self,
        assistant: &str,
        text: &str,
        thread: &ThreadRef,
    ) -> Result<String, String>;
}

/// What one pass over one home did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct NotifyPass {
    /// One line per key whose finished turn was posted or reconciled.
    pub posted: Vec<String>,
    /// One line per key, or per ledger, left for the next tick.
    pub errors: Vec<String>,
}

/// The thread a key's finished turn goes to: an event thread, so the turn
/// text reads as a report and the thread's tools are read-only.
/// Test: `super::tests::notify_tests::a_finished_key_posts_one_turn_and_records_it`.
pub fn thread_for(key: &str) -> ThreadRef {
    ThreadRef {
        origin: Origin::Event,
        key: format!("{THREAD_KEY_PREFIX}{key}"),
    }
}

/// The finished turn's text: the key, the target's state word and its
/// output (or [`NO_OUTPUT`]).
/// Test: `super::tests::notify_tests::a_finished_key_posts_one_turn_and_records_it`.
pub fn turn_text(key: &str, target: Target, live: &LiveState) -> String {
    let output = live
        .output
        .as_deref()
        .filter(|o| !o.trim().is_empty())
        .unwrap_or(NO_OUTPUT);
    format!(
        "Handoff `{key}` to {} finished.\nState: {}\n\nResult:\n{output}",
        target.as_str(),
        live.state
    )
}

/// The handle of a key that may still get a finished turn: dispatched to
/// tc, no cancel recorded, not resolved, not notified.
fn candidate(entry: &LedgerEntry) -> Option<&str> {
    match &entry.outcome {
        Outcome::Dispatched { handle, .. }
            if entry.target == Target::Tc
                && !entry.cancel_recorded()
                && entry.resolved.is_none()
                && entry.notified.is_none() =>
        {
            Some(handle.as_str())
        }
        _ => None,
    }
}

/// Why `entry` is too old for a finished turn at `now`, else `None`.
///
/// What: the age is `now` minus the entry's `dispatched_at` stamp; over
/// [`NOTICE_MAX_AGE_HOURS`] is too old, exactly at it is not. A missing or
/// non-RFC 3339 stamp is too old as well, so it never causes a post
/// (#13619).
/// Test: `super::tests::notify_tests::a_key_dispatched_before_the_age_limit_gets_no_turn`,
/// `super::tests::notify_tests::a_key_dispatched_inside_the_age_limit_gets_exactly_one_turn`,
/// `super::tests::notify_tests::an_unreadable_dispatch_time_gets_no_turn`.
fn too_old(entry: &LedgerEntry, now: DateTime<Utc>) -> Option<String> {
    let Some(raw) = entry.dispatched_at.as_deref() else {
        return Some("the ledger records no dispatch time".to_string());
    };
    let Ok(at) = DateTime::parse_from_rfc3339(raw) else {
        return Some(format!("the dispatch time `{raw}` is not RFC 3339"));
    };
    let age = now - at.with_timezone(&Utc);
    (age > chrono::Duration::hours(NOTICE_MAX_AGE_HOURS)).then(|| {
        format!("dispatched at {raw}, more than {NOTICE_MAX_AGE_HOURS} h before this tick")
    })
}

/// Post one turn for each newly finished keyed handoff of `home`.
///
/// What: see the module doc. A stopped instance, the relay-only `architect`
/// (#14124), or one with no handoff ledger is skipped with no read and no write. Keys run in key order; one
/// key's failure is reported and the others still run.
/// Test: `super::tests::notify_tests::a_finished_key_posts_one_turn_and_records_it`,
/// `super::tests::notify_tests::every_other_key_posts_nothing_and_writes_nothing`,
/// `super::tests::notify_tests::a_relay_only_instance_gets_no_finished_turn`,
/// `super::tests::notify_tests::a_crash_after_the_post_never_posts_a_second_turn`,
/// `super::tests::notify_tests::a_crash_before_the_post_posts_once_on_the_next_tick`,
/// `super::tests::notify_tests::an_unreadable_target_posts_nothing_and_writes_nothing`,
/// `super::tests::notify_tests::a_failed_post_leaves_the_intent_without_notified`,
/// `super::tests::notify_tests::a_key_dispatched_before_the_age_limit_gets_no_turn`,
/// `super::tests::notify_tests::a_skip_interrupted_before_notified_never_posts`.
pub async fn notify_home(
    home: &AssistantHome,
    reader: &dyn TargetReader,
    poster: &dyn FinishPoster,
) -> NotifyPass {
    let mut pass = NotifyPass::default();
    // #14124: a post to `architect` is always refused, so none is tried.
    if home.id().is_relay_only() || crate::lifecycle::refusal(home).is_some() {
        return pass;
    }
    let path = Ledger::path_for(home);
    if !path.exists() {
        return pass;
    }
    let entries = match Ledger::snapshot(&path) {
        Ok(snapshot) => snapshot.entries(),
        Err(e) => {
            pass.errors.push(format!("{}: {e}", home.id()));
            return pass;
        }
    };
    let mut keys: Vec<(&String, &LedgerEntry)> = entries.iter().collect();
    keys.sort_unstable_by_key(|(key, _)| *key);
    for (key, entry) in keys {
        let Some(handle) = candidate(entry) else {
            continue;
        };
        // #13619: an intent already recorded still reconciles, whatever its
        // age, so a crash after the post never posts a second turn.
        let result = match (&entry.notify_text, too_old(entry, Utc::now())) {
            (Some(text), _) => reconcile(home, key, text, poster).await,
            (None, Some(reason)) => skip_old(home, key, &reason).await,
            (None, None) => first_post(home, key, entry.target, handle, reader, poster).await,
        };
        match result {
            Ok(Some(line)) => pass.posted.push(line),
            Ok(None) => {}
            Err(e) => pass
                .errors
                .push(format!("{}: handoff `{key}`: {e}", home.id())),
        }
    }
    pass
}

/// Read the target; when it finished, record the intent and post once.
async fn first_post(
    home: &AssistantHome,
    key: &str,
    target: Target,
    handle: &str,
    reader: &dyn TargetReader,
    poster: &dyn FinishPoster,
) -> Result<Option<String>, String> {
    let live = match reader.read(target, handle).await {
        Ok(live) => live,
        Err(why) => {
            // #12797: Fail-Open — no read, no post and no write; retried next tick.
            tracing::warn!(instance = %home.id(), key, "handoff notify: state unavailable: {why}");
            return Ok(None);
        }
    };
    if live.finished != Some(true) {
        return Ok(None);
    }
    let fresh = turn_text(key, target, &live);
    let text = {
        let mut ledger = Ledger::open(&Ledger::path_for(home))
            .await
            .map_err(|e| e.to_string())?;
        let Some(entry) = ledger.entries().remove(key) else {
            return Ok(None);
        };
        if candidate(&entry).is_none() {
            return Ok(None);
        }
        match entry.notify_text {
            // A racing tick recorded first: post its text, the same turn.
            Some(recorded) => recorded,
            None => {
                ledger
                    .append(LedgerRecord::NotifyIntent {
                        v: ledger::LEDGER_RECORD_VERSION,
                        key: key.to_string(),
                        at: ledger::now(),
                        text: fresh.clone(),
                    })
                    .map_err(|e| e.to_string())?;
                fresh
            }
        }
    };
    post_and_record(home, key, &text, poster).await
}

/// Under the ledger lock, write a `notify_intent` holding [`SKIPPED_PREFIX`]
/// and `reason`, then `notified`, unless a racing tick recorded the key
/// first; posts nothing, reads no target (#13619).
async fn skip_old(home: &AssistantHome, key: &str, reason: &str) -> Result<Option<String>, String> {
    let mut ledger = Ledger::open(&Ledger::path_for(home))
        .await
        .map_err(|e| e.to_string())?;
    let Some(entry) = ledger.entries().remove(key) else {
        return Ok(None);
    };
    if candidate(&entry).is_none() || entry.notify_text.is_some() {
        return Ok(None);
    }
    let skip = LedgerRecord::NotifyIntent {
        v: ledger::LEDGER_RECORD_VERSION,
        key: key.to_string(),
        at: ledger::now(),
        text: format!("{SKIPPED_PREFIX}{reason}"),
    };
    ledger.append(skip).map_err(|e| e.to_string())?;
    ledger
        .append(LedgerRecord::Notified {
            v: ledger::LEDGER_RECORD_VERSION,
            key: key.to_string(),
            at: ledger::now(),
        })
        .map_err(|e| e.to_string())?;
    tracing::info!(instance = %home.id(), key, "handoff notify: no finished turn: {reason}");
    Ok(None)
}

/// A `notify_intent` with no `notified`: record a turn the thread already
/// holds, else post the recorded text again.
async fn reconcile(
    home: &AssistantHome,
    key: &str,
    text: &str,
    poster: &dyn FinishPoster,
) -> Result<Option<String>, String> {
    // #13619: a skip interrupted before `notified`; record it, never post it.
    if text.starts_with(SKIPPED_PREFIX) {
        record_notified(home, key).await?;
        return Ok(None);
    }
    let thread = ThreadStore::for_home(home)
        .load(&thread_for(key))
        .map_err(|e| e.to_string())?;
    let done = thread
        .as_ref()
        .and_then(|t| t.turns.last())
        .is_some_and(|turn| turn.state == TurnState::Done && turn.text == text);
    if done {
        // #12797: the earlier post landed; record it and never post again.
        record_notified(home, key).await?;
        return Ok(Some(format!(
            "handoff {key} ({}): finished turn already posted; recorded",
            home.id()
        )));
    }
    post_and_record(home, key, text, poster).await
}

/// Post `text` in the key's thread, then write `notified`. A failed post
/// writes nothing, so the `notify_intent` stays for the next tick.
async fn post_and_record(
    home: &AssistantHome,
    key: &str,
    text: &str,
    poster: &dyn FinishPoster,
) -> Result<Option<String>, String> {
    poster
        .post_finished(home.id().as_str(), text, &thread_for(key))
        .await
        .map_err(|e| format!("finished turn not posted: {e}; the next tick retries"))?;
    record_notified(home, key).await?;
    Ok(Some(format!(
        "handoff {key} ({}): finished turn posted",
        home.id()
    )))
}

/// Append `notified` for `key` under the ledger lock, unless one is there.
async fn record_notified(home: &AssistantHome, key: &str) -> Result<(), String> {
    let mut ledger = Ledger::open(&Ledger::path_for(home))
        .await
        .map_err(|e| e.to_string())?;
    if ledger
        .entries()
        .get(key)
        .is_some_and(|e| e.notified.is_some())
    {
        return Ok(());
    }
    ledger
        .append(LedgerRecord::Notified {
            v: ledger::LEDGER_RECORD_VERSION,
            key: key.to_string(),
            at: ledger::now(),
        })
        .map_err(|e| e.to_string())
}

/// The runner's [`TargetReader`]: tc `session.status` on the shared
/// `tcode serve` socket path, resolved without creating its directory.
///
/// Why: #12797 — the runner observes a finish and nothing else; this reader
/// holds a socket path and no client object.
/// What: tc is read with `session.status`; tm and the Architect are an
/// `Err`, since neither reports a per-task end.
/// Test: `super::tests::notify_tests::the_runner_reader_reads_tc_only`.
pub struct TcFinishReader {
    socket: Result<PathBuf, String>,
}

impl TcFinishReader {
    /// The reader of the shared `tcode serve` socket. Dials nothing.
    pub fn shared() -> Self {
        let socket = trusty_common::daemon_addr::daemon_socket_path_no_create(
            trusty_code::serve::uds::SOCKET_APP_NAME,
        )
        .map_err(|e| format!("cannot resolve the tcode socket: {e:#}"));
        Self { socket }
    }

    /// A reader of `socket`.
    pub fn at(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: Ok(socket.into()),
        }
    }
}

#[async_trait]
impl TargetReader for TcFinishReader {
    async fn read(&self, target: Target, handle: &str) -> Result<LiveState, String> {
        match target {
            Target::Tc => read_tc(self.socket.clone()?, handle).await,
            Target::Tm | Target::Architect => Err(format!(
                "{} reports no per-task end; the runner does not read it",
                target.as_str()
            )),
        }
    }
}
