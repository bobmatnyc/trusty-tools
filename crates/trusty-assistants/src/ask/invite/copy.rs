//! `meeting_invite_add_private_copy`: one private copy of an invite's latest
//! version on the owner calendar, only with the owner's yes (#12974).
//!
//! Why: "add it to my work calendar" must write exactly one event that
//! reaches nobody: no attendee, no RSVP, no notice, private. A lost answer
//! and a retry must not add a second one, and only a read-back may say
//! "created".
//! What: the call names the Gmail `query` and the invite `uid`; the tool
//! re-reads Gmail and copies the organizer's latest version, so the model
//! never supplies a time. The target is the configured `owner_calendar`
//! only; an unset account or calendar, a model-named calendar, or several
//! occurrences of one UID answer `needs_owner_choice` with nothing proposed.
//! Before any proposal or write the tool reads the copy's fixed id
//! ([`super::copy_event_id`]): a copy already there is reported from that
//! read. Otherwise the first call proposes through `crate::ask::approval`
//! and the second, after the owner's yes, creates with `sendUpdates=none`
//! and reads back ([`verdict`]).
//! Test: `crate::ask::invite::tests::copy_tests`.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::DateTime;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolResult};

use super::backend::InviteBackend;
use super::find::{InviteGroup, query_of, read_invites, uid_of};
use super::ics::Version;
use super::{COPY_SEARCH_MAX, COPY_TOOL_NAME, KIND_INVITE_PRIVATE_COPY, copy_event_id, is_token};
use crate::ask::approval::{
    ApprovalCtx, ApprovalError, AskTurn, PendingAction, permission, propose,
};
use crate::ask::bound_account::AccountError;
use crate::ask::calendar::STEERING_KEYS;
use crate::ask::gw_backend::{AccountSource, BackendError, account_refusal};
use crate::ask::workspace_edit::{GateScope, write_not_applied};

/// The only argument keys the tool reads; any other key is refused.
const ARG_KEYS: &[&str] = &["query", "uid", "approval_id"];

/// One checked private copy: where it goes and what it holds.
#[derive(Debug, Clone, PartialEq)]
pub struct PrivateCopy {
    pub account: String,
    pub calendar: String,
    pub event_id: String,
    pub uid: String,
    pub sequence: i64,
    pub source_message_id: String,
    pub title: String,
    /// Google's `start` / `end` objects.
    pub start: Value,
    pub end: Value,
    pub time_zone: String,
    pub join_link: Option<String>,
    pub location: Option<String>,
    pub organizer: Option<String>,
}

/// The `dateTime` or `date` of a Google time object, for display.
fn when(time: &Value) -> String {
    time.get("dateTime")
        .or_else(|| time.get("date"))
        .and_then(Value::as_str)
        .unwrap_or("?")
        .to_string()
}

impl PrivateCopy {
    /// The copy of `version`, the latest of `group`, for `calendar`.
    ///
    /// What: refuses a series (`RRULE`), a version with no start or end, and a
    /// time whose zone is not known; the caller handles a cancelled version.
    /// Test: `the_private_copy_has_no_guests_is_private_and_notifies_nobody`.
    pub fn from_version(
        account: &str,
        calendar: &str,
        group: &InviteGroup,
        version: &Version,
    ) -> Result<Self, String> {
        let event = &version.event;
        if event.series {
            return Err("the invite is a recurring series; this tool copies one meeting".into());
        }
        let (Some(start), Some(end)) = (&event.start, &event.end) else {
            return Err("the invite gives no start and end time".into());
        };
        let (Some(start_at), Some(end_at)) = (start.google(), end.google()) else {
            return Err("the invite's time zone is unknown; ask the owner for it".into());
        };
        let time_zone = start.zone_name().unwrap_or_else(|| "all-day".to_string());
        Ok(Self {
            account: account.to_string(),
            calendar: calendar.to_string(),
            event_id: copy_event_id(&group.uid, group.recurrence_id.as_deref()),
            uid: group.uid.clone(),
            sequence: event.sequence,
            source_message_id: version.message_id.clone(),
            title: event.summary.clone().unwrap_or_else(|| "(no title)".into()),
            start: start_at,
            end: end_at,
            time_zone,
            join_link: event.join_link.clone(),
            location: event.location.clone(),
            organizer: event.organizer.clone(),
        })
    }

    /// The event body: no `attendees` key, `visibility: private`, the fixed id.
    pub fn event(&self) -> Value {
        let mut lines = vec![
            "Private copy of a meeting invite, added by the assistant. It has no guests \
             and nobody was notified."
                .to_string(),
        ];
        if let Some(link) = &self.join_link {
            lines.push(format!("Join: {link}"));
        }
        if let Some(organizer) = &self.organizer {
            lines.push(format!("Organizer: {organizer}"));
        }
        lines.push(format!(
            "Source: Gmail message {}, UID {}, SEQUENCE {}.",
            self.source_message_id, self.uid, self.sequence
        ));
        let mut event = json!({
            "id": self.event_id, "summary": self.title,
            "start": self.start, "end": self.end,
            "visibility": "private", "description": lines.join("\n"),
        });
        if let Some(place) = self.location.as_ref().or(self.join_link.as_ref()) {
            event["location"] = json!(place);
        }
        event
    }

    /// The `create_event` fields: the body, and Google told to notify nobody.
    pub fn fields(&self) -> Value {
        json!({"event": self.event(), "send_updates": "none"})
    }

    /// The canonical payload the gate hashes.
    pub fn payload(&self) -> Value {
        json!({
            "action": "add_private_copy", "account": self.account,
            "calendar_id": self.calendar, "event_id": self.event_id,
            "title": self.title, "start": when(&self.start), "end": when(&self.end),
            "time_zone": self.time_zone, "join_link": self.join_link,
            "location": self.location, "visibility": "private",
            "attendees": "none", "notify": "nobody",
            "source_message_id": self.source_message_id, "uid": self.uid,
            "sequence": self.sequence,
        })
    }

    /// The owner-facing proposal.
    /// Test: `the_owners_yes_creates_one_copy_and_a_replay_writes_nothing`.
    pub fn owner_display(&self) -> String {
        format!(
            "add a private copy of a meeting to the owner's calendar\naccount: {}\n\
             calendar: {}\ntitle: {}\nstart: {}\nend: {}\ntime zone: {}\njoin link: {}\n\
             guests: none; nobody is notified; visibility: private\n\
             source: Gmail message {}, UID {}, SEQUENCE {}\n",
            self.account,
            self.calendar,
            self.title,
            when(&self.start),
            when(&self.end),
            self.time_zone,
            self.join_link.as_deref().unwrap_or("none"),
            self.source_message_id,
            self.uid,
            self.sequence,
        )
    }

    /// Why `event`, as read back, is not this copy; empty when it is.
    /// Test: `a_read_back_that_differs_is_never_reported_as_created`.
    pub fn differences(&self, event: &Value) -> Vec<&'static str> {
        let text = |key: &str| event.get(key).and_then(Value::as_str);
        let mut out = Vec::new();
        if text("id") != Some(self.event_id.as_str()) {
            out.push("id");
        }
        if text("status") == Some("cancelled") {
            out.push("cancelled");
        }
        if text("visibility") != Some("private") {
            out.push("visibility");
        }
        match event.get("attendees") {
            None | Some(Value::Null) => {}
            Some(Value::Array(list)) if list.is_empty() => {}
            Some(_) => out.push("attendees"),
        }
        if !same_time(&self.start, event.get("start")) {
            out.push("start");
        }
        if !same_time(&self.end, event.get("end")) {
            out.push("end");
        }
        out
    }
}

/// Whether Google's stored time `got` is the instant (or date) `want`.
fn same_time(want: &Value, got: Option<&Value>) -> bool {
    let Some(got) = got else {
        return false;
    };
    if let Some(date) = want.get("date") {
        return got.get("date") == Some(date);
    }
    let instant = |v: &Value| {
        v.get("dateTime")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
    };
    matches!((instant(want), instant(got)), (Some(a), Some(b)) if a == b)
}

/// A refusal: nothing was proposed or written.
fn refuse(cause: &str) -> ToolResult {
    ToolResult::err(format!("{COPY_TOOL_NAME}: not added: {cause}"))
}

/// The answer that sends the question back to the owner; nothing proposed.
/// Test: `an_unset_or_ambiguous_target_asks_the_owner_and_records_nothing`.
pub fn needs_owner_choice(cause: &str) -> Value {
    json!({
        "status": "needs_owner_choice", "written": false, "proposed": false, "cause": cause,
        "note": "Nothing was proposed or written. Ask the owner which Google account and \
                 calendar the copy should go to. This tool adds it only to the owner calendar \
                 set in this assistant's config.toml (`[gworkspace] owner_calendar`).",
    })
}

/// The answer to a call with no approval id.
fn proposed(
    gate: Result<Result<PendingAction, ApprovalError>, tokio::task::JoinError>,
    copy: &PrivateCopy,
) -> ToolResult {
    match gate {
        Ok(Ok(pending)) => ToolResult::ok(
            json!({
                "status": "permission_needed", "written": false,
                "approval_id": pending.id, "kind": KIND_INVITE_PRIVATE_COPY,
                "calendar": copy.calendar, "event_id": copy.event_id,
                "owner_display": copy.owner_display(),
                "note": "Nothing was written. Show owner_display and ask the owner to reply \
                         yes; then call again with the same query and uid plus this approval_id.",
            })
            .to_string(),
        ),
        Ok(Err(e)) => refuse(&format!(
            "the permission request could not be recorded: {e}"
        )),
        Err(_) => refuse("the permission request did not complete"),
    }
}

/// The answer from a read-back `event` of the copy.
///
/// Why: #12974 — "created" or "already there" rests only on what Google
/// returns for the copy's id, and a stored event that differs is never
/// reported as the copy.
/// What: `status` when [`PrivateCopy::differences`] is empty, else
/// `differs_from_request`; carries the read-back, the calendar link and the
/// create error when the create answer was an error.
/// Test: `a_lost_create_answer_is_read_back_and_a_retry_adds_no_second_event`,
/// `a_read_back_that_differs_is_never_reported_as_created`.
pub fn verdict(
    status: &str,
    written: Value,
    copy: &PrivateCopy,
    event: &Value,
    create_error: Option<&BackendError>,
) -> Value {
    let differences = copy.differences(event);
    let verified = differences.is_empty();
    let status = if verified {
        status
    } else {
        "differs_from_request"
    };
    let note = if verified {
        "The copy was read back from the calendar as stored. Give the owner the link."
    } else {
        "The event stored under the copy's id differs from the request (see differences). \
         It is NOT verified as the private copy. Do not repeat the call; tell the owner."
    };
    let attendees = event
        .get("attendees")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    json!({
        "status": status,
        "written": written, "verified": verified, "differences": differences,
        "calendar": copy.calendar, "event_id": copy.event_id,
        "link": event.get("htmlLink"),
        "read_back": {
            "id": event.get("id"), "summary": event.get("summary"),
            "start": event.get("start"), "end": event.get("end"),
            "status": event.get("status"), "visibility": event.get("visibility"),
            "attendees": attendees,
        },
        "create_error": create_error.map(ToString::to_string),
        "source_message_id": copy.source_message_id, "uid": copy.uid,
        "sequence": copy.sequence, "note": note,
    })
}

/// The answer when no read-back shows the copy after a write call.
fn unconfirmed(status: &str, copy: &PrivateCopy, written: Value, note: String) -> ToolResult {
    ToolResult::ok(
        json!({
            "status": status, "written": written, "verified": false,
            "calendar": copy.calendar, "event_id": copy.event_id, "note": note,
        })
        .to_string(),
    )
}

/// The private copy tool. Test: `crate::ask::invite::tests::copy_tests`.
pub struct InviteCopyTool {
    source: AccountSource,
    backend: Arc<dyn InviteBackend>,
    scope: GateScope,
}

impl InviteCopyTool {
    /// A tool over an account source, a backend and a gate scope; touches nothing.
    pub fn new(source: AccountSource, backend: Arc<dyn InviteBackend>, scope: GateScope) -> Self {
        Self {
            source,
            backend,
            scope,
        }
    }

    /// The checked copy, a `needs_owner_choice` / `cancelled` answer
    /// (`Err(Ok(..))`), or a refusal (`Err(Err(..))`).
    async fn checked(
        &self,
        args: &Value,
    ) -> Result<(PrivateCopy, Option<String>), Result<Value, ToolResult>> {
        if let Some(key) = STEERING_KEYS.iter().find(|k| args.get(**k).is_some()) {
            return Err(Ok(needs_owner_choice(&format!(
                "the call named `{key}`, but the target is fixed by the owner's config"
            ))));
        }
        let Some(map) = args.as_object() else {
            return Err(Err(refuse("arguments must be an object")));
        };
        if let Some(key) = map.keys().find(|k| !ARG_KEYS.contains(&k.as_str())) {
            return Err(Err(refuse(&format!("`{key}` is not an argument"))));
        }
        let bad = |cause: String| -> Result<Value, ToolResult> { Err(refuse(&cause)) };
        let query = query_of(args).map_err(bad)?;
        let uid = uid_of(args)
            .map_err(bad)?
            .ok_or_else(|| bad("`uid` is required".into()))?;
        let approval_id = match map.get("approval_id") {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) if is_token(id, 64) => Some(id.clone()),
            Some(_) => return Err(bad("`approval_id` is not an approval id".into())),
        };
        let account = match self.source.resolve().await {
            Ok(account) => account,
            // #12974: an unset account is a question for the owner, not an error.
            Err(e @ (AccountError::NoBinding { .. } | AccountError::Empty { .. })) => {
                return Err(Ok(needs_owner_choice(&e.to_string())));
            }
            Err(e) => return Err(Err(account_refusal(COPY_TOOL_NAME, &e))),
        };
        let Some(calendar) = account.owner_calendar().map(str::to_string) else {
            return Err(Ok(needs_owner_choice(
                "no owner calendar is set (`[gworkspace] owner_calendar`), so there is no work \
                 calendar to add it to",
            )));
        };
        let reading = read_invites(
            self.backend.as_ref(),
            &account.identity,
            &query,
            COPY_SEARCH_MAX,
        )
        .await
        .map_err(|e| bad(format!("Gmail could not be searched: {e}")))?;
        let groups: Vec<&InviteGroup> = reading.groups.iter().filter(|g| g.uid == uid).collect();
        let group = match groups.as_slice() {
            [] => {
                return Err(bad(
                    "no invite with this uid is in the messages the query matched".into(),
                ));
            }
            [one] => *one,
            _ => {
                return Err(Ok(needs_owner_choice(
                    "several occurrences of a series carry this uid; ask which date is meant",
                )));
            }
        };
        let latest = group
            .latest()
            .ok_or_else(|| bad("no organizer version of this invite was found".into()))?;
        if latest.event.cancelled() {
            return Err(Ok(json!({
                "status": "cancelled", "written": false, "proposed": false,
                "source_message_id": latest.message_id, "uid": uid,
                "note": "The organizer's latest version cancels the meeting. Nothing was added.",
            })));
        }
        let copy =
            PrivateCopy::from_version(&account.identity, &calendar, group, latest).map_err(bad)?;
        Ok((copy, approval_id))
    }

    /// The permitted create, then the read-back of the copy's id.
    ///
    /// What: a create error is never the end: the copy is read back. Found →
    /// [`verdict`]. Not found after a refusal that proves nothing was written
    /// ([`write_not_applied`]) → not added. Not found after any other error →
    /// `outcome_unknown`; a failed read-back → `state_unknown`. A create
    /// answered but not read back → `written_unverified`.
    /// Test: `a_lost_create_answer_is_read_back_and_a_retry_adds_no_second_event`,
    /// `a_lost_answer_and_a_failed_read_back_stay_unknown_until_a_retry_reads_it`.
    async fn apply(&self, copy: &PrivateCopy) -> ToolResult {
        let backend = self.backend.as_ref();
        let sent = backend
            .create_event(&copy.account, &copy.calendar, copy.fields())
            .await;
        let back = backend
            .get_event(&copy.account, &copy.calendar, &copy.event_id)
            .await;
        let retry = "Call this tool again with the same query and uid and no approval_id: it \
                     reads the calendar first and never adds a second copy.";
        match (sent, back) {
            (Ok(_), Ok(event)) => ToolResult::ok(
                verdict("created_verified", json!(true), copy, &event, None).to_string(),
            ),
            (Err(cause), Ok(event)) => ToolResult::ok(
                verdict("created_verified", json!(true), copy, &event, Some(&cause)).to_string(),
            ),
            (Ok(_), Err(e)) => unconfirmed(
                "written_unverified",
                copy,
                json!(true),
                format!(
                    "Google accepted the create, but reading the copy back failed ({e}), so \
                     it is NOT verified. {retry}"
                ),
            ),
            (Err(cause), Err(BackendError::Rejected(404))) if write_not_applied(&cause) => {
                refuse(&format!(
                    "{cause}; a read-back confirms no copy; the permission was used; a new \
                     permission is needed"
                ))
            }
            (Err(cause), Err(BackendError::Rejected(404))) => unconfirmed(
                "outcome_unknown",
                copy,
                json!("unknown"),
                format!(
                    "The create request failed ({cause}) and a read-back found no copy now. \
                     It is NOT known whether it was added. {retry}"
                ),
            ),
            (Err(cause), Err(e)) => unconfirmed(
                "state_unknown",
                copy,
                json!("unknown"),
                format!(
                    "The create request failed ({cause}) and reading the copy back failed \
                     ({e}), so whether it was added is unknown. {retry}"
                ),
            ),
        }
    }

    async fn run(&self, args: &Value, turn: AskTurn) -> ToolResult {
        let (copy, approval_id) = match self.checked(args).await {
            Ok(checked) => checked,
            Err(Ok(answer)) => return ToolResult::ok(answer.to_string()),
            Err(Err(refusal)) => return refusal,
        };
        // #12974: read the fixed id first; a copy already there is never written again.
        let backend = self.backend.as_ref();
        match backend
            .get_event(&copy.account, &copy.calendar, &copy.event_id)
            .await
        {
            Ok(event) if event.get("status").and_then(Value::as_str) != Some("cancelled") => {
                let answer = verdict("already_present", json!(false), &copy, &event, None);
                return ToolResult::ok(answer.to_string());
            }
            Ok(_) => {
                return refuse(
                    "a copy with this id was deleted from the calendar earlier, and Google \
                     keeps a deleted id",
                );
            }
            Err(BackendError::Rejected(404)) => {}
            Err(e) => {
                return refuse(&format!(
                    "the owner calendar could not be read ({e}), so whether a copy exists is \
                     unknown"
                ));
            }
        }
        let payload = copy.payload();
        let ctx = ApprovalCtx {
            home: self.scope.home.clone(),
            instance: self.scope.instance.clone(),
            turn,
            account: copy.account.clone(),
        };
        let kind = KIND_INVITE_PRIVATE_COPY;
        let Some(id) = approval_id else {
            let gate = tokio::task::spawn_blocking(move || propose(&ctx, kind, &payload)).await;
            return proposed(gate, &copy);
        };
        let gate = tokio::task::spawn_blocking(move || permission(&ctx, kind, &id, &payload)).await;
        match gate {
            Ok(Ok(approved)) if approved.account == copy.account && approved.kind == kind => {
                self.apply(&copy).await
            }
            Ok(Ok(_)) => refuse(
                "the permission does not match this account and action; the permission was used",
            ),
            Ok(Err(refused)) => refuse(&format!("permission refused: {refused}")),
            Err(_) => refuse("the permission check did not complete"),
        }
    }
}

#[async_trait]
impl ToolExecutor for InviteCopyTool {
    fn name(&self) -> &str {
        COPY_TOOL_NAME
    }

    fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": COPY_TOOL_NAME,
                "description": "Add a PRIVATE copy of a meeting invite's latest version to the \
                    owner's work calendar (the owner calendar set for this assistant): no \
                    guests, no RSVP, nobody notified. Give the same Gmail query and the invite \
                    uid that meeting_invite_find reported. Call once without approval_id \
                    (nothing is written; you get the text the owner approves), then, after the \
                    owner replies yes, again with the SAME arguments plus approval_id. The \
                    answer is confirmed by reading the copy back.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": {"type": "string",
                            "description": "The Gmail search used to find the invite."},
                        "uid": {"type": "string", "description": "The invite's uid."},
                        "approval_id": {"type": "string",
                            "description": "Second call only: the approval_id returned."}
                    },
                    "required": ["query", "uid"]
                }
            }
        })
    }

    /// Why: #12974 — the one write to the owner's calendar passes the owner's
    /// yes and is reported only from a read-back.
    /// What: reads the ask turn on the calling task, then [`Self::run`].
    /// Test: `the_owners_yes_creates_one_copy_and_a_replay_writes_nothing`,
    /// `a_copy_without_the_owners_yes_writes_nothing`.
    async fn execute(&self, args: Value) -> ToolResult {
        // #12974: the task-local turn is read before any blocking hop.
        let turn = AskTurn::current_or(self.scope.fallback_thread.clone());
        self.run(&args, turn).await
    }
}
