//! The recording calendar fake, the roster fixture, and the shared helpers'
//! tests (#12453).
//!
//! Why: the calendar and conflict tool tests assert which account and which
//! calendar every backend call named, so the fake records both, and nothing
//! here reaches a network or a real token store. All names are synthetic.
//! Test: this module IS the test.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use super::*;
use crate::channels::accounts::SignInCheck;

/// One call the fake received.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Call {
    pub op: &'static str,
    pub account: String,
    pub calendar_id: String,
    pub event_id: Option<String>,
    pub fields: Value,
}

/// A calendar backend that records every call and answers from fixtures.
#[derive(Default)]
pub(crate) struct RecordingCalendar {
    calls: Mutex<Vec<Call>>,
    /// Listing answers by calendar id; an absent id answers no events.
    pub lists: HashMap<String, Result<Value, BackendError>>,
    /// The answer to every create and update; `None` echoes an event.
    pub write: Option<Result<Value, BackendError>>,
    /// The answer to every delete.
    pub delete: Option<BackendError>,
}

impl RecordingCalendar {
    pub(crate) fn calls(&self) -> Vec<Call> {
        self.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }

    fn record(&self, op: &'static str, account: &str, calendar: &str, id: Option<&str>, f: Value) {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push(Call {
                op,
                account: account.to_string(),
                calendar_id: calendar.to_string(),
                event_id: id.map(str::to_string),
                fields: f,
            });
        }
    }

    fn written(&self) -> Result<Value, BackendError> {
        match &self.write {
            Some(answer) => answer.clone(),
            None => Ok(json!({"id": "evt001", "status": "confirmed", "summary": "Synthetic"})),
        }
    }
}

#[async_trait]
impl CalendarBackend for RecordingCalendar {
    async fn list_events(
        &self,
        account: &str,
        calendar_id: &str,
        time_min: &str,
        time_max: &str,
    ) -> Result<Value, BackendError> {
        let range = json!({"time_min": time_min, "time_max": time_max});
        self.record("list", account, calendar_id, None, range);
        match self.lists.get(calendar_id) {
            Some(answer) => answer.clone(),
            None => Ok(json!({"timeZone": "UTC", "items": []})),
        }
    }

    async fn create_event(
        &self,
        account: &str,
        cal: &str,
        f: Value,
    ) -> Result<Value, BackendError> {
        self.record("create", account, cal, None, f);
        self.written()
    }

    async fn update_event(
        &self,
        account: &str,
        cal: &str,
        event_id: &str,
        f: Value,
    ) -> Result<Value, BackendError> {
        self.record("update", account, cal, Some(event_id), f);
        self.written()
    }

    async fn delete_event(&self, account: &str, cal: &str, id: &str) -> Result<(), BackendError> {
        self.record("delete", account, cal, Some(id), json!({}));
        match &self.delete {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }
}

/// A probe with one fixed answer.
pub(crate) struct FixedProbe(pub Result<bool, &'static str>);

impl SignInProbe for FixedProbe {
    fn signed_in(&self, _check: &SignInCheck<'_>) -> Result<bool, &'static str> {
        self.0
    }
}

/// One assistant `alpha` whose channels file holds `accounts_json`.
pub(crate) fn alpha_source(
    accounts_json: &str,
    probe: Result<bool, &'static str>,
) -> (tempfile::TempDir, AccountSource) {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("alpha.toml"), "[agent]\nname='alpha'\n").expect("manifest");
    let channels = format!(r#"{{"bindings":[],"accounts":{accounts_json}}}"#);
    std::fs::write(dir.path().join("alpha.channels.json"), channels).expect("channels");
    let dirs: Vec<PathBuf> = vec![dir.path().to_path_buf()];
    let source = AccountSource::new(dirs, "alpha", Arc::new(FixedProbe(probe)));
    (dir, source)
}

/// The one-gworkspace-row table the tool tests start from.
pub(crate) const ALPHA_ACCOUNT: &str = "alpha-cal";

pub(crate) fn alpha_row(calendar: &str) -> String {
    format!(r#"[{{"provider":"gworkspace","identity":"{ALPHA_ACCOUNT}"{calendar}}}]"#)
}

/// #12453 B: an empty account never reaches trusty-gworkspace.
#[test]
fn an_empty_account_is_refused_before_any_request() {
    assert_eq!(require_account(""), Err(BackendError::NoAccount));
    assert_eq!(require_account("  "), Err(BackendError::NoAccount));
    assert_eq!(require_account(ALPHA_ACCOUNT), Ok(ALPHA_ACCOUNT));
}

/// #12453 D, fail-closed: a 403/404 returned as data is a refusal.
#[test]
fn a_rejected_response_is_an_error_never_a_result() {
    let refused = json!({"error": "synthetic body", "status": 404});
    assert_eq!(rejected_status(&refused), Some(404));
    assert_eq!(accepted(refused), Err(BackendError::Rejected(404)));
    assert_eq!(rejected_status(&json!({"id": "evt001"})), None);
    let text = BackendError::Rejected(403).to_string();
    assert!(!text.contains("synthetic body"), "{text}");
}

/// #12453 B: the three keys the backend sets win over anything in `fields`.
#[test]
fn write_arguments_always_carry_the_bound_account() {
    let stray = json!({"account": "other", "calendar_id": "other-cal", "summary": "S"});
    let args = event_args("create", ALPHA_ACCOUNT, "primary", stray);
    assert_eq!(args["account"], ALPHA_ACCOUNT);
    assert_eq!(args["calendar_id"], "primary");
    assert_eq!(args["action"], "create");
    assert_eq!(args["summary"], "S");
}

/// Query and path components cannot add a parameter or a path segment.
#[test]
fn components_are_percent_encoded() {
    assert_eq!(
        encode_component("2026-12-06T05:00:00+00:00"),
        "2026-12-06T05%3A00%3A00%2B00%3A00"
    );
    assert_eq!(encode_component("a/b&c=d"), "a%2Fb%26c%3Dd");
    assert_eq!(encode_component("cal@example.com"), "cal%40example.com");
}
