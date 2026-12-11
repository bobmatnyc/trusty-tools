//! `account_change_alerts` of `fleet-poll.py` (#12294 C3, freeze 2b2096bf06).
//!
//! Why: after a `/login` the Architect must hear of the new Claude account
//! within one cycle, without being asked (Bob 2026-12-05, ar-Tdj@1205).
//! What: [`account_change_alerts`] reads the machine's account through the
//! caller's `detect` (the script's `usage.detect_account`); first sight only
//! records it in `state["account_seen"]`, a change moves the record and
//! raises one `account_change` alert. No account found: nothing, state kept.
//! Unwired: the Python poller stays the live writer until the cutover (#12301).
//! Known gap: a stored list or object prints as its JSON text, where
//! Python's `str()` prints its repr.
//! Test: `account_change_matches_the_freeze_goldens`.

use serde_json::{Map, Value};

use crate::classify::alerts::fingerprint;
use crate::classify::{Alert, alert};

/// `str(v)` of a stored JSON value.
fn py_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        other => other.to_string(),
    }
}

/// One `account_change` alert when the account differs from the last one seen.
///
/// Why: see the module doc.
/// What: `detect()` empty or `None`: `[]`. Else the old record (null counts
/// as none) is replaced; a first sight or the same account is `[]`; a change
/// is one alert, fingerprint `sha1("account_change{old}>{new}@{int(now)}")[:12]`.
/// Test: `account_change_matches_the_freeze_goldens`.
pub fn account_change_alerts(
    state: &mut Map<String, Value>,
    now: f64,
    detect: impl FnOnce() -> Option<String>,
) -> Vec<Alert> {
    let Some(acct) = detect().filter(|a| !a.is_empty()) else {
        return Vec::new();
    };
    let old = state.insert("account_seen".to_owned(), Value::String(acct.clone()));
    let old = match old {
        None | Some(Value::Null) => return Vec::new(),
        Some(Value::String(s)) if s == acct => return Vec::new(),
        Some(v) => py_text(&v),
    };
    let fp = fingerprint(&format!(
        "account_change{old}>{acct}@{}",
        now.trunc() as i64
    ));
    let detail = format!(
        "Claude account changed {old} -> {acct}: confirm tm-architect is renamed, then run scripts/fleet-relaunch.sh --dry-run and scripts/fleet-relaunch.sh"
    );
    vec![alert("account_change", &fp, &detail, "", "", now)]
}
