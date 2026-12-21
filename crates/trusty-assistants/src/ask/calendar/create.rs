//! One own-calendar create: recorded, sent, read back, and reconciled when
//! its result is unknown (#13784).
//!
//! Why: a create whose answer was lost may be on the calendar. Reported as
//! failed, it is sent again and the owner has two events; reported as done on
//! the answer alone, he may have none.
//! What: [`CreateGate::create`] first settles every unresolved earlier create
//! on the calendar by reading its event id ([`CreateGate::reconcile`]), then
//! records the attempt with an id chosen here, sends it and reads that id
//! back. The answer is one [`Outcome`]; only a matching read-back is a
//! success. The record's lock is held while reconciling and recording, so two
//! creates never both pass, and not while sending: an attempt in flight in
//! another process reads as unknown.
//! Test: `super::create_tests` — the whole module;
//! `crate::ask::tests::google_writes_tests::an_unknown_approved_create_is_unknown_and_a_retry_finds_it`.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat};
use serde_json::{Value, json};
use trusty_code::tools::ToolResult;

use super::create_book::{Attempt, Book, BookError, CREATE_RECORD_VERSION, End, Entry, Wanted};
use crate::ask::config::DEFAULT_TIMEOUT_SECS;
use crate::ask::gw_backend::{BackendError, CalendarBackend};
use crate::ask::workspace_edit::write_not_applied;
use crate::assistants::AssistantHome;
use crate::assistants::project::read_home_config;

/// The shortest settle window, in seconds.
const MIN_SETTLE_SECS: u64 = 900;

/// The settle window is at least this many ask timeouts.
const SETTLE_TIMEOUTS: u64 = 4;

/// The calendar access roles that read events; `freeBusyReader` and `none` do
/// not, and an unknown role proves nothing.
const EVENT_READING_ROLES: &[&str] = &["reader", "writer", "owner"];

/// How long after a create is recorded an absent read does not settle it.
///
/// Why: the send is cut off after `timeout_secs`, the ask's own timeout, but
/// Google may still apply a request it already received. The window must
/// outlast the send with a margin for that.
/// What: 15 minutes, or four ask timeouts when the owner set a longer one.
/// Test: `super::create_tests::the_settle_window_outlasts_the_ask_timeout`.
pub(super) fn settle_secs(timeout_secs: u64) -> u64 {
    MIN_SETTLE_SECS.max(timeout_secs.saturating_mul(SETTLE_TIMEOUTS))
}

/// Wall-clock seconds; a test sets its own, so no test waits out a window.
pub trait UnixClock: Send + Sync {
    /// Unix seconds now.
    fn now(&self) -> i64;
}

/// The system clock.
struct SystemClock;

impl UnixClock for SystemClock {
    fn now(&self) -> i64 {
        chrono::Utc::now().timestamp()
    }
}

/// What one create call came to.
#[derive(Debug, Clone, PartialEq)]
enum Outcome {
    /// The event was read back and matches this request. `already`: an earlier
    /// send of this request made it, and this call sent nothing.
    Verified { already: bool, event: Value },
    /// Proven: this call put nothing on the calendar.
    NotWritten { cause: String },
    /// This request may or may not be on the calendar.
    Unknown { attempt: Attempt, why: String },
    /// Nothing was sent: another request's create is still unknown.
    Blocked { attempt: Attempt, why: String },
    /// Nothing was sent: an earlier create was found, and it is not this
    /// request, or no longer matches it.
    EarlierFound {
        event: Value,
        differences: Vec<&'static str>,
    },
}

/// The one way `own_calendar` creates an event. Test: `super::create_tests`.
pub struct CreateGate {
    home: AssistantHome,
    clock: Arc<dyn UnixClock>,
}

impl CreateGate {
    /// The gate of `home`, on the system clock; touches nothing.
    pub fn for_home(home: &AssistantHome) -> Self {
        Self::with_clock(home, Arc::new(SystemClock))
    }

    /// [`Self::for_home`] on `clock` (the test seam).
    pub fn with_clock(home: &AssistantHome, clock: Arc<dyn UnixClock>) -> Self {
        Self {
            home: home.clone(),
            clock,
        }
    }

    /// Create the event of `fields` on `calendar` as `account`, or say exactly
    /// what is known. A record or config that cannot be read sends nothing.
    pub(super) async fn create(
        &self,
        backend: &dyn CalendarBackend,
        account: &str,
        calendar: &str,
        fields: Value,
    ) -> ToolResult {
        let outcome = self.run(backend, account, calendar, fields).await;
        answer(outcome.unwrap_or_else(|e| unusable(&e)))
    }

    async fn run(
        &self,
        backend: &dyn CalendarBackend,
        account: &str,
        calendar: &str,
        mut fields: Value,
    ) -> Result<Outcome, BookError> {
        let wanted = Wanted::of(&fields)?;
        let timeout_secs = self.ask_timeout()?;
        let bound = Duration::from_secs(timeout_secs);
        let mut book = Book::open(&self.home).await?;
        let earlier = book.earlier(account, calendar, &wanted.request_sha256);
        let reuse = match self
            .reconcile(backend, &mut book, account, &wanted, earlier, bound)
            .await
        {
            Ok(reuse) => reuse,
            Err(stop) => return Ok(*stop),
        };
        let reused = reuse.is_some();
        let now = self.clock.now();
        let window = i64::try_from(settle_secs(timeout_secs)).unwrap_or(i64::MAX);
        let attempt = Attempt {
            v: CREATE_RECORD_VERSION,
            attempt: uuid::Uuid::new_v4().simple().to_string(),
            event_id: reuse.unwrap_or_else(new_event_id),
            at: now,
            settle_after: now.saturating_add(window),
            account: account.to_string(),
            calendar: calendar.to_string(),
            request_sha256: wanted.request_sha256,
            title_sha256: wanted.title_sha256,
            start: wanted.start,
            end: wanted.end,
        };
        // #13784: on disk before the send; a drop or crash from here on leaves
        // the attempt unresolved. `Wanted::of` proved `event` is an object.
        book.begin(attempt.clone())?;
        drop(book);
        fields["event"]["id"] = json!(attempt.event_id);

        let sent = bounded(bound, backend.create_event(account, calendar, fields)).await;
        // #13784: a reused id may be recorded as absent, which needs the proof.
        let back = if reused {
            find(backend, account, &attempt, bound).await
        } else {
            read(backend, account, &attempt, bound).await.map(Some)
        };
        let (outcome, end) = judge(&attempt, reused, sent, back);
        if let Some(end) = end {
            self.settle(&attempt, end).await;
        }
        Ok(outcome)
    }

    /// Settle each of `earlier` by reading its event id, or stop the create.
    ///
    /// Why: while an earlier create is unknown, any new send may be the
    /// second event.
    /// What: `Ok` is the event id to reuse, when an absent earlier attempt was
    /// this same request. `Err` is the answer that ends the call with nothing
    /// sent: the event is there, its absence is not proven ([`find`]), or it is
    /// absent and the settle window had not ended when the read began, or it is
    /// on another account's `primary`, which this account cannot read. Time
    /// alone never settles an attempt; only a read does.
    /// Test: `super::create_tests::an_absent_read_inside_the_window_refuses_and_one_after_it_releases`,
    /// `super::create_tests::an_unknown_create_on_primary_holds_its_address_under_another_account`,
    /// `super::create_tests::time_passing_without_a_read_never_releases`,
    /// `super::create_tests::an_unreachable_calendar_is_never_read_as_absent`,
    /// `super::create_tests::a_failed_read_then_a_changed_title_sends_nothing`.
    async fn reconcile(
        &self,
        backend: &dyn CalendarBackend,
        book: &mut Book,
        account: &str,
        wanted: &Wanted,
        earlier: Vec<Entry>,
        bound: Duration,
    ) -> Result<Option<String>, Box<Outcome>> {
        let mut reuse = None;
        for Entry { attempt, .. } in earlier {
            // #13784: another account's `primary` cannot be read from here, so
            // only that account's next create can settle the attempt.
            if !attempt.readable_as(account) {
                let why = "an earlier create on another account's own calendar is unknown, and \
                           this account cannot read that calendar to settle it"
                    .to_string();
                return Err(Box::new(Outcome::Blocked { attempt, why }));
            }
            let same = attempt.request_sha256 == wanted.request_sha256;
            // Taken before the read: only a read made after the window counts.
            let now = self.clock.now();
            let window_over = now >= attempt.settle_after;
            let why = match find(backend, account, &attempt, bound).await {
                Ok(Some(event)) => {
                    let differences = attempt.differences(&event);
                    if differences.is_empty() || window_over {
                        noted(book.settle(&attempt, End::Found, now));
                        return Err(Box::new(if same && differences.is_empty() {
                            Outcome::Verified {
                                already: true,
                                event,
                            }
                        } else {
                            Outcome::EarlierFound { event, differences }
                        }));
                    }
                    differs(&differences)
                }
                Ok(None) if window_over => {
                    book.settle(&attempt, End::Absent, now)
                        .map_err(|e| Box::new(unusable(&e)))?;
                    if same {
                        reuse = Some(attempt.event_id);
                    }
                    continue;
                }
                Ok(None) => {
                    "a read does not show the event yet, and it may still arrive".to_string()
                }
                Err(e) => format!("the calendar could not be read ({e})"),
            };
            return Err(Box::new(if same {
                Outcome::Unknown { attempt, why }
            } else {
                Outcome::Blocked { attempt, why }
            }));
        }
        Ok(reuse)
    }

    /// Record `end`; a record that cannot be opened stays unresolved.
    async fn settle(&self, attempt: &Attempt, end: End) {
        let opened = Book::open(&self.home).await;
        noted(opened.and_then(|mut book| book.settle(attempt, end, self.clock.now())));
    }

    /// The ask's `timeout_secs`, which also bounds each call here: `ta
    /// approve` runs outside the ask loop and has no timeout of its own.
    fn ask_timeout(&self) -> Result<u64, BookError> {
        let config = read_home_config(&self.home).map_err(|_| BookError::Config)?;
        let set = config.and_then(|c| c.ask.timeout_secs);
        Ok(set.unwrap_or(DEFAULT_TIMEOUT_SECS).max(1))
    }
}

/// The outcome when the record or the config cannot be used: nothing is sent.
fn unusable(error: &BookError) -> Outcome {
    Outcome::NotWritten {
        cause: format!(
            "{error}, so nothing was sent by this call. Whether an earlier create is still \
             unconfirmed could not be checked"
        ),
    }
}

/// Warn when an end was not recorded. The attempt stays unresolved, so the
/// next create reads its id again; the outcome already known still stands.
fn noted(settled: Result<(), BookError>) {
    if let Err(e) = settled {
        tracing::warn!(error = %e, "own_calendar: a create's end was not recorded");
    }
}

/// A fresh event id: `ta` plus 32 hex digits, in Google's alphabet
/// (`0-9a-v`). Random, because Google keeps a deleted event's id.
fn new_event_id() -> String {
    format!("ta{}", uuid::Uuid::new_v4().simple())
}

/// `call`, or [`BackendError::Request`] once `bound` has passed.
async fn bounded(
    bound: Duration,
    call: impl Future<Output = Result<Value, BackendError>>,
) -> Result<Value, BackendError> {
    tokio::time::timeout(bound, call)
        .await
        .unwrap_or(Err(BackendError::Request))
}

/// One read of `attempt`'s event by its id, as `account`.
async fn read(
    backend: &dyn CalendarBackend,
    account: &str,
    attempt: &Attempt,
    bound: Duration,
) -> Result<Value, BackendError> {
    let call = backend.get_event(account, &attempt.calendar, &attempt.event_id);
    bounded(bound, call).await
}

/// `attempt`'s event read as `account`; `Ok(None)` proves it is not there.
///
/// Why: #13784 — Google answers 404 for a missing event and also for a
/// calendar the account cannot see, so a 404 alone proves nothing.
/// What: after a 404, a listing over the attempt's times must succeed with a
/// role that reads events and must not hold the id; then the id is read once
/// more. That second read covers what a listing leaves out (a cancelled or a
/// moved event) and access that came back after the first read. Anything else
/// is an error: not proven.
/// Test: `super::create_tests::an_unreachable_calendar_is_never_read_as_absent`,
/// `super::create_tests::an_event_a_listing_leaves_out_is_still_found`,
/// `super::create_tests::an_absent_read_inside_the_window_refuses_and_one_after_it_releases`.
async fn find(
    backend: &dyn CalendarBackend,
    account: &str,
    attempt: &Attempt,
    bound: Duration,
) -> Result<Option<Value>, BackendError> {
    match read(backend, account, attempt, bound).await {
        Err(BackendError::Rejected(404)) => {}
        other => return other.map(Some),
    }
    let listing = backend.list_events(account, &attempt.calendar, &attempt.start, &attempt.end);
    if !lists_without(&bounded(bound, listing).await?, &attempt.event_id) {
        return Err(BackendError::Unexpected);
    }
    match read(backend, account, attempt, bound).await {
        Err(BackendError::Rejected(404)) => Ok(None),
        other => other.map(Some),
    }
}

/// Whether `listed` is a listing by an account that reads events, without `id`.
fn lists_without(listed: &Value, id: &str) -> bool {
    let role = listed.get("accessRole").and_then(Value::as_str);
    let items = listed.get("items").and_then(Value::as_array);
    role.is_some_and(|role| EVENT_READING_ROLES.contains(&role))
        && items.is_some_and(|items| {
            let mut ids = items.iter().map(|e| e.get("id").and_then(Value::as_str));
            ids.all(|listed| listed != Some(id))
        })
}

fn differs(differences: &[&str]) -> String {
    format!(
        "the event read back differs from the request in: {}",
        differences.join(", ")
    )
}

/// The outcome of a send and its read-back, and the end to record, if known.
///
/// What: only a read-back that matches is a success, whatever the create
/// answered. Only an error that proves nothing was applied
/// ([`write_not_applied`]) is "not written"; for a reused id the event must
/// also be proven absent ([`find`]), since an earlier send may have landed.
/// All else is unknown and stays unresolved.
/// Test: `super::create_tests::each_outcome_is_distinct_in_the_tool_result`,
/// `super::create_tests::a_read_back_that_differs_is_not_success`,
/// `super::create_tests::a_refused_resend_without_access_stays_unknown`.
fn judge(
    attempt: &Attempt,
    reused: bool,
    sent: Result<Value, BackendError>,
    back: Result<Option<Value>, BackendError>,
) -> (Outcome, Option<End>) {
    let unknown = |why: String| {
        let attempt = attempt.clone();
        (Outcome::Unknown { attempt, why }, None)
    };
    match (sent, back) {
        (_, Ok(Some(event))) => {
            let differences = attempt.differences(&event);
            if !differences.is_empty() {
                return unknown(differs(&differences));
            }
            let verified = Outcome::Verified {
                already: false,
                event,
            };
            (verified, Some(End::Found))
        }
        // #13784: a 404 alone does not prove a reused id absent.
        (Err(cause), back) if write_not_applied(&cause) && (!reused || back == Ok(None)) => {
            // A reused id keeps its record, so the next retry reads it first.
            let end = if reused { End::Absent } else { End::NotWritten };
            let cause = cause.to_string();
            (Outcome::NotWritten { cause }, Some(end))
        }
        (Ok(_), back) => unknown(format!(
            "Google accepted the request, but the event could not be read back ({})",
            unread(back)
        )),
        (Err(cause), back) => unknown(format!(
            "the request got no usable answer ({cause}), and the event could not be read back \
             ({})",
            unread(back)
        )),
    }
}

/// Why a read-back showed no event.
fn unread(back: Result<Option<Value>, BackendError>) -> String {
    match back {
        Err(e) => e.to_string(),
        Ok(_) => "the calendar holds no event with its id".to_string(),
    }
}

/// `secs` as RFC 3339, for the "check after" time.
fn stamp(secs: i64) -> Option<String> {
    DateTime::from_timestamp(secs, 0).map(|at| at.to_rfc3339_opts(SecondsFormat::Secs, true))
}

/// The receipt of an event read from the calendar.
fn receipt(event: &Value) -> Value {
    json!({"event_id": event.get("id"), "link": event.get("htmlLink"),
           "start": event.get("start"), "end": event.get("end")})
}

/// The tool result of `outcome`.
///
/// Why: the model, the claim guard and `ta approve` act on this text; success
/// alone is `ok`, and unknown says so in `written` ([`is_unknown`]).
/// What: JSON. An error result names no title or other event text.
/// Test: `super::create_tests::each_outcome_is_distinct_in_the_tool_result`.
fn answer(outcome: Outcome) -> ToolResult {
    let body = match outcome {
        Outcome::Verified { already, event } => {
            let (status, note) = if already {
                (
                    "already_present",
                    "An earlier send of this same request made this event; this call read it \
                     back and sent nothing. There is one event.",
                )
            } else {
                ("created_verified", "The event was read back as requested.")
            };
            let body = json!({"status": status, "written": true, "verified": true,
                              "calendar": "own", "receipt": receipt(&event),
                              "event": super::event_view(&event), "note": note});
            return ToolResult::ok(body.to_string());
        }
        Outcome::NotWritten { cause } => json!({
            "status": "not_written", "written": false, "verified": false, "cause": cause,
        }),
        Outcome::Unknown { attempt, why } => json!({
            "status": "outcome_unknown", "written": "unknown", "verified": false,
            "calendar": "own", "event_id": attempt.event_id, "cause": why,
            "check_after": stamp(attempt.settle_after),
            "note": "It is NOT known whether this event is on the calendar. Tell the owner \
                     exactly that: do not say it was added, and do not say it failed. To check, \
                     call again with the SAME arguments: the calendar is read first. Until a \
                     check settles it, nothing new is sent to this calendar.",
        }),
        Outcome::Blocked { attempt, why } => json!({
            "status": "blocked_by_unknown_create", "written": false, "verified": false,
            "calendar": "own", "cause": why,
            "earlier": {"event_id": attempt.event_id, "start": attempt.start,
                        "end": attempt.end, "written": "unknown"},
            "check_after": stamp(attempt.settle_after),
            "note": "Nothing was sent by this call. An EARLIER create on this calendar is still \
                     unknown: it may or may not be there. Tell the owner so. Nothing new is sent \
                     to this calendar until a read settles it; each call reads again.",
        }),
        Outcome::EarlierFound { event, differences } => json!({
            "status": "earlier_create_found", "written": false, "verified": false,
            "calendar": "own", "receipt": receipt(&event), "differences": differences,
            "note": "Nothing was sent by this call. An EARLIER create whose result was unknown \
                     did reach the calendar: see receipt, and differences for what changed since. \
                     Tell the owner. Call again only if he still wants this event as well.",
        }),
    };
    ToolResult::err(body.to_string())
}

/// Whether `result` is a create whose outcome is unknown.
///
/// Why: `ta approve` must record and show such a run as unknown, not failed.
/// Test: `super::create_tests::each_outcome_is_distinct_in_the_tool_result`.
pub(crate) fn is_unknown(result: &ToolResult) -> bool {
    result.is_error()
        && serde_json::from_str::<Value>(result.content()).is_ok_and(|v| v["written"] == "unknown")
}
