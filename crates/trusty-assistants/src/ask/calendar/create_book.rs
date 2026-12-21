//! The record of own-calendar creates, written before each send (#13784).
//!
//! Why: an answer can be lost after Google stored the event. Only a record
//! made before the send lets a later call, a restarted daemon or the separate
//! `ta approve` process find that event instead of making a second one.
//! What: `<home>/stores/calendar_creates.jsonl`, append-only and exclusively
//! locked (the [`LockedJsonl`] format of `pending_actions.jsonl`). One
//! `attempt` line before a send; one `settled` line when its end is known. An
//! attempt with no `settled` line is unresolved, and so unknown. It holds the
//! title only as a hash, and no description, place or guest.
//! Size: an append to a file of [`MAX_LINES`] lines first drops every
//! finished attempt but the newest [`KEEP_FINISHED`]; an unresolved attempt is
//! always kept. A file that cannot be read or parsed is an error, never "no
//! earlier attempt". An unterminated last line is quarantined, as in the other
//! stores: an attempt is sent only after its whole line was synced, so such a
//! line was never sent.
//! Test: `super::create_tests` — the record tests.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

use crate::ask::approval::payload_hash;
use crate::ask::invite::private_copy::same_time;
use crate::assistants::AssistantHome;
use crate::channels::accounts::DEFAULT_OWN_CALENDAR;
use crate::handoff::ledger::{JsonlRecord, LockedJsonl, sync_parent};

/// File name of the record inside the home's `stores/` dir.
pub const CALENDAR_CREATES_FILE: &str = "calendar_creates.jsonl";

/// Record format version written by this build.
pub(super) const CREATE_RECORD_VERSION: u32 = 1;

/// Lines the file may hold before an append cleans it up.
pub(super) const MAX_LINES: usize = 200;

/// Finished attempts a cleanup keeps, the newest first.
pub(super) const KEEP_FINISHED: usize = 50;

/// Why the record could not be used. Nothing is sent after it.
#[derive(Debug, Error)]
pub(super) enum BookError {
    /// The file's path and what was wrong with it.
    #[error("the record of earlier creates could not be used ({0})")]
    Store(String),
    #[error("the assistant's config.toml could not be read")]
    Config,
    #[error("the request has no title, start or end")]
    Request,
}

fn store_err(e: impl std::fmt::Display) -> BookError {
    BookError::Store(e.to_string())
}

/// One create, recorded before it is sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Attempt {
    pub v: u32,
    /// Unique per send; a resend of one event id is a new attempt.
    pub attempt: String,
    /// The id chosen for the event and sent with it.
    pub event_id: String,
    /// Unix seconds when it was recorded.
    pub at: i64,
    /// Unix seconds before which an absent read does not settle it.
    pub settle_after: i64,
    pub account: String,
    pub calendar: String,
    /// SHA-256 of the whole request, without the event id.
    pub request_sha256: String,
    pub title_sha256: String,
    /// RFC 3339, as requested.
    pub start: String,
    pub end: String,
}

/// How an attempt ended. Each end is proven; unknown has no `settled` line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum End {
    /// The event was read back by its id, so that id is spent.
    Found,
    /// Proven absent (`super::create::find`) after the settle window. A retry
    /// of the same request reuses the id, so a late landing cannot make two events.
    Absent,
    /// The send's own error proves Google applied nothing.
    NotWritten,
}

/// One line of the record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "rec", rename_all = "snake_case")]
pub(super) enum CreateRecord {
    Attempt(Attempt),
    Settled {
        v: u32,
        event_id: String,
        attempt: String,
        at: i64,
        end: End,
    },
}

impl JsonlRecord for CreateRecord {
    const VERSION: u32 = CREATE_RECORD_VERSION;
    fn version(&self) -> u32 {
        match self {
            Self::Attempt(attempt) => attempt.v,
            Self::Settled { v, .. } => *v,
        }
    }
}

/// What one request asks for, as the record and the read-back compare it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Wanted {
    pub request_sha256: String,
    pub title_sha256: String,
    pub start: String,
    pub end: String,
}

impl Wanted {
    /// Read from the `manage_events` create fields, before an id is added.
    pub(super) fn of(fields: &Value) -> Result<Self, BookError> {
        let text = |at: &str| {
            let found = fields.pointer(at).and_then(Value::as_str);
            found.map(str::to_string).ok_or(BookError::Request)
        };
        Ok(Self {
            request_sha256: payload_hash(fields),
            title_sha256: title_hash(&text("/event/summary")?),
            start: text("/start_time")?,
            end: text("/end_time")?,
        })
    }
}

fn title_hash(title: &str) -> String {
    payload_hash(&json!(title))
}

impl Attempt {
    /// Why `event`, as read back, is not the event this attempt asked for;
    /// empty when it is.
    /// Test: `super::create_tests::a_read_back_that_differs_is_not_success`.
    pub(super) fn differences(&self, event: &Value) -> Vec<&'static str> {
        let text = |key: &str| event.get(key).and_then(Value::as_str);
        let same = |want: &str, key: &str| same_time(&json!({"dateTime": want}), event.get(key));
        let mut out = Vec::new();
        if text("id") != Some(self.event_id.as_str()) {
            out.push("id");
        }
        if text("status") == Some("cancelled") {
            out.push("cancelled");
        }
        if text("summary").map(title_hash).as_deref() != Some(self.title_sha256.as_str()) {
            out.push("title");
        }
        if !same(&self.start, "start") {
            out.push("start");
        }
        if !same(&self.end, "end") {
            out.push("end");
        }
        out
    }

    /// Whether this attempt is known to be on the calendar `account` calls
    /// `calendar`.
    ///
    /// What: one id is one calendar, except `primary`, which each account has
    /// its own of and which may also be named by its address.
    /// Test: `super::create_tests::an_unknown_create_blocks_only_its_own_calendar`.
    fn names_same(&self, account: &str, calendar: &str) -> bool {
        if is_primary(&self.calendar) || is_primary(calendar) {
            return self.account == account;
        }
        self.calendar.eq_ignore_ascii_case(calendar)
    }

    /// Whether this attempt may be on the calendar `account` calls `calendar`.
    ///
    /// What: [`Self::names_same`], or another account's `primary` against an
    /// address, since that address may be the same calendar.
    /// Test: `super::create_tests::an_unknown_create_blocks_only_its_own_calendar`,
    /// `super::create_tests::an_unknown_create_on_primary_holds_its_address_under_another_account`.
    fn may_be_on(&self, account: &str, calendar: &str) -> bool {
        // #13784: one account's `primary` may be the address another account names.
        let across = self.account != account && is_primary(&self.calendar) != is_primary(calendar);
        across || self.names_same(account, calendar)
    }

    /// Whether `account` reads this attempt's calendar by the name it was sent to.
    ///
    /// Why: #13784 — `primary` read as another account is that account's own
    /// calendar, so its absence proves nothing about this attempt.
    /// Test: `super::create_tests::an_unknown_create_on_primary_holds_its_address_under_another_account`.
    pub(super) fn readable_as(&self, account: &str) -> bool {
        !is_primary(&self.calendar) || self.account == account
    }
}

/// Whether `calendar` is the account-relative name of its own calendar.
fn is_primary(calendar: &str) -> bool {
    calendar == DEFAULT_OWN_CALENDAR
}

/// One event id's latest attempt and its end; `None` is unresolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Entry {
    pub attempt: Attempt,
    pub end: Option<End>,
}

/// Fold the lines into one entry per event id, the oldest attempt first.
///
/// What: a later `attempt` of an id replaces the earlier one. `found` settles
/// the id whatever attempt saw it; any other end settles only the attempt it
/// names, so a slow process cannot close a newer send.
/// Test: `super::create_tests::a_late_settle_does_not_close_a_newer_send`.
pub(super) fn fold(records: &[CreateRecord]) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::new();
    for record in records {
        match record {
            CreateRecord::Attempt(attempt) => {
                out.retain(|e| e.attempt.event_id != attempt.event_id);
                out.push(Entry {
                    attempt: attempt.clone(),
                    end: None,
                });
            }
            CreateRecord::Settled {
                event_id,
                attempt,
                end,
                ..
            } => {
                if let Some(entry) = out.iter_mut().find(|e| e.attempt.event_id == *event_id)
                    && entry.end != Some(End::Found)
                    && (*end == End::Found || entry.attempt.attempt == *attempt)
                {
                    entry.end = Some(*end);
                }
            }
        }
    }
    out
}

/// The record, locked for as long as this value lives.
#[derive(Debug)]
pub(super) struct Book {
    log: LockedJsonl<CreateRecord>,
}

impl Book {
    /// The file's path under `home`. Touches no filesystem.
    pub(super) fn path_for(home: &AssistantHome) -> PathBuf {
        home.stores_dir().join(CALENDAR_CREATES_FILE)
    }

    /// Open (creating), lock and read the record.
    pub(super) async fn open(home: &AssistantHome) -> Result<Self, BookError> {
        let log = LockedJsonl::open(&Self::path_for(home))
            .await
            .map_err(store_err)?;
        Ok(Self { log })
    }

    /// The entries a create must settle before it may send: every unresolved
    /// one that may be on this calendar, and an absent one of the same request
    /// on this same calendar, whose id the retry reuses.
    pub(super) fn earlier(&self, account: &str, calendar: &str, request: &str) -> Vec<Entry> {
        fold(self.log.records())
            .into_iter()
            .filter(|e| match e.end {
                None => e.attempt.may_be_on(account, calendar),
                // #13784: a settled attempt holds nothing; only a sure match reuses its id.
                Some(End::Absent) => {
                    e.attempt.request_sha256 == request && e.attempt.names_same(account, calendar)
                }
                Some(End::Found | End::NotWritten) => false,
            })
            .collect()
    }

    /// Record `attempt` durably, cleaning the file up first when it is full.
    /// Test: `super::create_tests::cleanup_drops_finished_and_keeps_unresolved_records`.
    pub(super) fn begin(&mut self, attempt: Attempt) -> Result<(), BookError> {
        let records = self.log.records();
        let created = records.is_empty();
        if records.len() >= MAX_LINES {
            let keep = kept(records);
            self.log.rewrite(keep).map_err(store_err)?;
        }
        self.log
            .append(CreateRecord::Attempt(attempt))
            .map_err(store_err)?;
        if created {
            // A new file's directory entry must survive a power loss too.
            sync_parent(self.log.path()).map_err(store_err)?;
        }
        Ok(())
    }

    /// Record how `attempt` ended. After an error the attempt is unresolved
    /// still, and this handle must not append again: part of a line may stand.
    pub(super) fn settle(&mut self, attempt: &Attempt, end: End, at: i64) -> Result<(), BookError> {
        let settled = CreateRecord::Settled {
            v: CREATE_RECORD_VERSION,
            event_id: attempt.event_id.clone(),
            attempt: attempt.attempt.clone(),
            at,
            end,
        };
        self.log.append(settled).map_err(store_err)
    }
}

/// The lines a cleanup keeps: every unresolved attempt, and the newest
/// [`KEEP_FINISHED`] finished ones with their end.
pub(super) fn kept(records: &[CreateRecord]) -> Vec<CreateRecord> {
    let entries = fold(records);
    let finished = entries.iter().filter(|e| e.end.is_some()).count();
    let mut surplus = finished.saturating_sub(KEEP_FINISHED);
    let mut out = Vec::new();
    for Entry { attempt, end } in entries {
        if end.is_some() && surplus > 0 {
            surplus -= 1;
            continue;
        }
        let settled = end.map(|end| CreateRecord::Settled {
            v: CREATE_RECORD_VERSION,
            event_id: attempt.event_id.clone(),
            attempt: attempt.attempt.clone(),
            at: attempt.at,
            end,
        });
        out.push(CreateRecord::Attempt(attempt));
        out.extend(settled);
    }
    out
}
