//! `ta handoff <instance> --cancel <key>`: stop a dispatched handoff at its
//! target, once (#12797).
//!
//! Why: a handed-off task can run for hours. The owner needs one step, naming
//! the key, that stops it at tm or tc and records that it was stopped, and a
//! crash part way must never stop it twice.
//! What:
//! - [`parse_cancel_args`] — `<instance> --cancel <key>`.
//! - [`cancel`] — classifies the key from both ledgers read without their
//!   locks ([`from_ledgers`]); every refusal returns there, with no target
//!   call and no write. A dispatched key is then handled under the handoff
//!   ledger lock: read the target's state through a [`TargetReader`], write
//!   `cancel_intent`, call the target's cancel through a [`TargetCanceller`],
//!   write `cancelled`. A `cancel_intent` with no `cancelled` (a crash)
//!   reconciles: a stopped target gets `cancelled` written with no call; a
//!   running one is called once.
//! - [`LiveTargets`] cancels with tm `session_stop` (the session stays
//!   resumable) and tc `session.cancel`. A tm handle is the instance's one
//!   durable session, so stopping it stops every handoff sent into it.
//! - [`CancelReport::ends_cancelled`] — the exit-status rule: zero only for a
//!   key that ends cancelled; every other refusal and error exits non-zero.
//! - [`refuse_cancelled`] — the check `ta approve` makes before a replay.
//!
//! Test: `super::tests::cancel_tests` — the whole module;
//! `handoff_cancel_stops_a_tc_handoff_once_and_reconciles`,
//! `handoff_cancel_of_an_unknown_key_exits_nonzero_and_writes_nothing`
//! (`tests/handoff_cli.rs`).

use async_trait::async_trait;
use serde::Serialize;

use super::approvals::escaped_json;
use super::clients::{CallError, StdioTm, UdsTc};
use super::ledger::{self, Ledger, LedgerRecord};
use super::status::{LedgerState, LiveState, LiveTargets, TargetReader, from_ledgers};
use super::{HandoffError, Target, validate_key};
use crate::assistants::AssistantHome;

/// tm session states that mean the session no longer runs.
const TM_STOPPED: [&str; 4] = ["stopped", "errored", "decommissioned", "deleted"];

/// A parsed `ta handoff <instance> --cancel <key>` command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelArgs {
    pub instance: String,
    pub key: String,
}

/// Parse the words after `handoff` for `--cancel`.
///
/// What: exactly `<instance> --cancel <key>`, the key not starting with
/// `--`; anything else is [`HandoffError::Usage`].
/// Test: `super::tests::cancel_tests::cancel_arguments_parse`.
pub fn parse_cancel_args(rest: &[String]) -> Result<CancelArgs, HandoffError> {
    match rest {
        [instance, flag, key] if flag == "--cancel" && !key.starts_with("--") => Ok(CancelArgs {
            instance: instance.clone(),
            key: key.clone(),
        }),
        _ => Err(HandoffError::Usage),
    }
}

/// The cancel call a target answers.
#[async_trait]
pub trait TargetCanceller: Send + Sync {
    /// Ask `target` to stop `handle`'s work. `Ok` only when the target
    /// confirmed the stop.
    async fn cancel(&self, target: Target, handle: &str) -> Result<(), CallError>;
}

#[async_trait]
impl TargetCanceller for LiveTargets {
    async fn cancel(&self, target: Target, handle: &str) -> Result<(), CallError> {
        match target {
            Target::Tm => self.tm.session_stop(handle).await,
            Target::Tc => self.tc.session_cancel(handle).await,
            Target::Architect => Err(CallError::NotSent(
                "the Architect has no cancel for a message it was sent".to_string(),
            )),
        }
    }
}

/// What a cancel did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CancelOutcome {
    /// The target was asked once, now, and stopped the work.
    Cancelled,
    /// An earlier attempt's call had already stopped the work; only the
    /// `cancelled` row was written.
    Reconciled,
    /// Nothing was sent and nothing was written; `reason` says why.
    Refused,
}

/// What `--cancel` prints, as one JSON line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CancelReport {
    pub key: String,
    pub target: Target,
    pub outcome: CancelOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// Why nothing was done; set only for [`CancelOutcome::Refused`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl CancelReport {
    fn refused(key: &str, target: Target, reason: impl Into<String>) -> Self {
        Self {
            key: key.to_string(),
            target,
            outcome: CancelOutcome::Refused,
            handle: None,
            reason: Some(reason.into()),
        }
    }

    /// Whether the key ends cancelled: cancelled or reconciled by this call,
    /// or already cancelled before it. Every other refusal is `false`.
    ///
    /// Why: the exit status of `--cancel` must tell a caller whether the work
    /// was stopped, not only whether the command ran.
    /// What: `true` unless the outcome is [`CancelOutcome::Refused`] for any
    /// reason but [`ALREADY_CANCELLED`].
    /// Test: `super::tests::cancel_tests::only_a_key_that_ends_cancelled_exits_zero`.
    pub fn ends_cancelled(&self) -> bool {
        self.outcome != CancelOutcome::Refused || self.reason.as_deref() == Some(ALREADY_CANCELLED)
    }

    fn stopped(key: String, target: Target, handle: String, outcome: CancelOutcome) -> Self {
        Self {
            key,
            target,
            outcome,
            handle: Some(handle),
            reason: None,
        }
    }
}

/// Whether `live` says the work no longer runs: tc's own `finished`, else
/// (tm) a [`TM_STOPPED`] state.
/// Test: `super::tests::cancel_tests::a_stopped_target_reads_as_stopped`.
pub fn is_stopped(live: &LiveState) -> bool {
    live.finished
        .unwrap_or_else(|| TM_STOPPED.contains(&live.state.as_str()))
}

/// Cancel `key`'s work at its target, at most once.
///
/// What, in order:
/// 1. A stopped instance is [`HandoffError::Stopped`]; a bad key is
///    [`HandoffError::InvalidKey`]; a key in neither ledger is
///    [`HandoffError::UnknownKey`]. Nothing is read from the target.
/// 2. A key that is proposed, declined, failed, of unknown outcome, already
///    cancelled, or sent to the Architect is [`CancelOutcome::Refused`],
///    with no target call and no write.
/// 3. Under the handoff ledger lock, a dispatched key is checked again, and
///    the target's state is read; a failed read is
///    [`HandoffError::CancelUnverified`], with no call and no write.
/// 4. A stopped target with no `cancel_intent` is refused (the work already
///    finished); with one, `cancelled` is written and nothing is called
///    ([`CancelOutcome::Reconciled`]).
/// 5. A running target: `cancel_intent` is appended and synced unless one is
///    recorded, the target's cancel is called once, then `cancelled` is
///    appended. A failed call is [`HandoffError::CancelFailed`] and
///    `cancelled` is not written.
///
/// Test: `super::tests::cancel_tests::cancel_calls_the_target_once_between_two_rows`,
/// `super::tests::cancel_tests::every_refusal_calls_nothing_and_writes_nothing`,
/// `super::tests::cancel_tests::a_crash_after_the_call_reconciles_without_a_second_call`,
/// `super::tests::cancel_tests::a_crash_before_the_call_calls_once_on_rerun`,
/// `super::tests::cancel_tests::a_failed_call_leaves_the_intent_without_cancelled`,
/// `super::tests::cancel_tests::an_unreadable_target_calls_nothing_and_writes_nothing`.
pub async fn cancel(
    home: &AssistantHome,
    key: &str,
    reader: &dyn TargetReader,
    canceller: &dyn TargetCanceller,
) -> Result<CancelReport, HandoffError> {
    // #12797: the same stopped-instance rule as dispatch and resolve.
    if let Some(reason) = crate::lifecycle::refusal(home) {
        return Err(HandoffError::Stopped(reason));
    }
    let key = validate_key(key)?;
    let recorded = from_ledgers(home, &key)?;
    let target = recorded.target;
    let handle = match (recorded.ledger, recorded.handle) {
        (Some(LedgerState::Dispatched), Some(handle)) if target != Target::Architect => handle,
        (ledger, _) => return Ok(CancelReport::refused(&key, target, refusal(ledger, target))),
    };
    let path = Ledger::path_for(home);
    // A key recorded only in the approvals ledger has no handoff ledger to
    // write; never create one to say so.
    if !path.exists() {
        return Ok(CancelReport::refused(&key, target, NOT_IN_LEDGER));
    }
    let mut ledger = Ledger::open(&path).await?;
    let requested = match ledger.entries().remove(&key) {
        Some(entry) if entry.cancelled.is_some() => {
            return Ok(CancelReport::refused(&key, target, ALREADY_CANCELLED));
        }
        Some(entry) => entry.cancel_requested.is_some(),
        None => return Ok(CancelReport::refused(&key, target, NOT_IN_LEDGER)),
    };
    let live = match reader.read(target, &handle).await {
        Ok(live) => live,
        Err(detail) => return Err(HandoffError::CancelUnverified { key, detail }),
    };
    if is_stopped(&live) {
        if !requested {
            let reason = format!(
                "it already finished at {} (state `{}`); nothing was sent",
                target.as_str(),
                live.state
            );
            return Ok(CancelReport::refused(&key, target, reason));
        }
        // #12797: an earlier attempt's call stopped it; record, never re-call.
        ledger.append(row(&key, true))?;
        return Ok(CancelReport::stopped(
            key,
            target,
            handle,
            CancelOutcome::Reconciled,
        ));
    }
    if !requested {
        ledger.append(row(&key, false))?;
    }
    if let Err(e) = canceller.cancel(target, &handle).await {
        let (CallError::NotSent(detail) | CallError::Unknown(detail)) = e;
        return Err(HandoffError::CancelFailed {
            key,
            target,
            detail,
        });
    }
    ledger.append(row(&key, true))?;
    Ok(CancelReport::stopped(
        key,
        target,
        handle,
        CancelOutcome::Cancelled,
    ))
}

const NOT_IN_LEDGER: &str = "the handoff ledger has no dispatch for this key; nothing was sent";
const ALREADY_CANCELLED: &str = "it is already cancelled; nothing was sent";

/// A `cancel_intent` (`done == false`) or `cancelled` row for `key`, now.
fn row(key: &str, done: bool) -> LedgerRecord {
    let (v, key, at) = (
        ledger::LEDGER_RECORD_VERSION,
        key.to_string(),
        ledger::now(),
    );
    if done {
        LedgerRecord::Cancelled { v, key, at }
    } else {
        LedgerRecord::CancelIntent { v, key, at }
    }
}

/// The plain reason a key in `ledger` state is not cancelled.
fn refusal(ledger: Option<LedgerState>, target: Target) -> String {
    match ledger {
        Some(LedgerState::Proposed) => {
            "it is still a proposal and never ran; `ta decline` refuses it".to_string()
        }
        Some(LedgerState::Declined) => "it was declined and never ran".to_string(),
        Some(LedgerState::Failed) => "it never reached the target; nothing runs".to_string(),
        Some(LedgerState::OutcomeUnknown) => {
            "no handle is recorded, so there is nothing to stop; check the target".to_string()
        }
        Some(LedgerState::Cancelled) => ALREADY_CANCELLED.to_string(),
        Some(LedgerState::Dispatched) | None if target == Target::Architect => {
            "the Architect has no cancel for a message it was sent".to_string()
        }
        Some(LedgerState::Dispatched) | None => NOT_IN_LEDGER.to_string(),
    }
}

/// Refuse `key` when the handoff ledger records a cancel for it.
///
/// Why: #12797 — `ta approve` replays a dispatched key from the approvals
/// ledger without opening the handoff ledger; a cancel there must stop that
/// replay too.
/// What: reads the handoff ledger without its lock; a key with a
/// `cancel_intent` or `cancelled` row is [`HandoffError::Cancelled`].
/// Test: `super::tests::cancel_tests::a_cancelled_key_never_dispatches_or_replays`.
pub(crate) fn refuse_cancelled(home: &AssistantHome, key: &str) -> Result<(), HandoffError> {
    let entry = Ledger::snapshot(&Ledger::path_for(home))?
        .entries()
        .remove(key);
    match entry {
        Some(entry) if entry.cancel_recorded() => Err(HandoffError::Cancelled {
            key: key.to_string(),
        }),
        _ => Ok(()),
    }
}

/// `ta handoff <instance> --cancel <key>`.
///
/// What: parses with [`parse_cancel_args`], resolves the instance home (an
/// unknown instance is an error), runs [`cancel`] over [`LiveTargets`], and
/// prints the [`CancelReport`] as one JSON line. Exit zero only when the key
/// ends cancelled ([`CancelReport::ends_cancelled`]): cancelled now, or
/// already cancelled. Every other refusal (proposed, declined, failed,
/// finished, no handle), an unknown key and every error exit non-zero, the
/// reason on stderr.
/// Test: `handoff_cancel_stops_a_tc_handoff_once_and_reconciles`,
/// `handoff_cancel_of_an_unknown_key_exits_nonzero_and_writes_nothing`,
/// `handoff_cancel_stops_a_tm_session_once`,
/// `handoff_cancel_of_a_finished_key_exits_nonzero_and_calls_nothing` (`tests/handoff_cli.rs`).
pub async fn run(rest: &[String]) -> anyhow::Result<()> {
    let args = parse_cancel_args(rest)?;
    let home = crate::ask::daemon::resolve_home(None, &args.instance)?;
    let targets = LiveTargets {
        tm: StdioTm::new("tm"),
        tc: UdsTc::shared(),
    };
    let report = cancel(&home, &args.key, &targets, &targets).await?;
    println!("{}", escaped_json(&report)?);
    // #12797: nonzero when nothing was cancelled, so a caller can tell.
    if !report.ends_cancelled() {
        let reason = report.reason.as_deref().unwrap_or_default();
        anyhow::bail!("`{}` was not cancelled: {reason}", report.key);
    }
    Ok(())
}
