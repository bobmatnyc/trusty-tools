//! `run-tool`: whether one tool call of a separate run may go on (#13886).
//!
//! Why: the run may only read the files its record names, unchanged, while the
//! record is live and its user is in good standing (SPEC SU-19, SU-20, SU-22).
//! What: [`allows`] judges the call and writes both rows under the users
//! directory's lock: the shared `audit.jsonl` first, the run's `guard.jsonl`
//! last. An allow row in `guard.jsonl` alone is still no proof: see [`last_row`].
//! Every refused call counts toward the user's suspension, except before the
//! run has started: the self-test in state `checking` must not suspend anyone.
//! Test: `tests/secondary_run_tool.rs`.

use std::path::Path;
use std::time::Duration;

use super::hook::{Gate, Why, run_row, s, token};
use super::locked;
use super::record::{self, Record, State};
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::{dumps, get};
use crate::secondary::audit::audit;
use crate::secondary::decide::{Decision, burst_denies};
use crate::secondary::fsio::{SyncFn, decode, fsync};
use crate::secondary::registry::match_sender;
use crate::secondary::time::Stamp;
use crate::sha256::sha256_hex;

/// Why: the one decision of the hook (module doc).
/// What: `true` only when [`judge`] has no objection and both rows are written.
/// Test: `a_listed_file_is_allowed_with_one_row_in_each_log`,
/// `a_missing_or_linked_run_log_denies`, `a_held_users_lock_denies`.
pub(super) fn allows(users: &Path, id: &str, input: &[u8], wait: Duration, gate: &Gate) -> bool {
    let Ok(users) = record::resolved(users) else {
        return false;
    };
    // A lock that stays held is an error, and so a denial.
    locked(&users, wait, || step(&users, id, input, wait, gate)).unwrap_or(false)
}

fn step(users: &Path, id: &str, input: &[u8], wait: Duration, gate: &Gate) -> bool {
    // Read under the lock: another run's row may not be newer than this clock.
    let now = Stamp::now_utc();
    let call = decode(input).ok().and_then(|t| loads(&t).ok());
    let call = call.unwrap_or(PyValue::Null);
    let loaded = record::load(users, id).ok();
    let verdict = match &loaded {
        None => Err(("SU-20", "record")),
        Some(rec) => judge(&call, rec, users, now),
    };
    let (decision, (rule, code)) = words(verdict);
    let mut dec = Decision::new(decision, rule, code);
    if record::is_id(id) {
        dec.request_id = id.to_owned();
    }
    if let Some(rec) = &loaded {
        dec.channel = rec.channel.clone();
        // #13886: a denial with a user counts toward that user's suspension.
        if !matches!(rec.state, State::Received | State::Checking) {
            dec.user = rec.user.clone();
        }
    }
    let row = vec![
        ("session_id", token(get(&call, "session_id"))),
        ("tool_use_id", token(get(&call, "tool_use_id"))),
        ("tool", token(get(&call, "tool_name"))),
        ("input_sha256", s(&input_hash(&call))),
    ];
    // The text stays empty: a refused command or file text must not be kept.
    let shared = audit(users, &dec, "", now).is_ok();
    shared && last_row(users, id, &row, verdict, wait, fsync, gate) && verdict.is_ok()
}

/// Why: a row that was written but not synced denies the call, and the allow row
/// must not stand alone then.
/// What: writes the per-run row, unless the time limit has passed. When an
/// allow row was begun and failed, a `deny` row for the same `tool_use_id`,
/// code `unsynced`, follows if it can. That is no guarantee: an allow row alone
/// never proves that a call went on.
/// Test: `an_allow_row_that_cannot_be_synced_is_followed_by_a_deny_row`.
fn last_row(
    users: &Path,
    id: &str,
    call: &[(&str, PyValue)],
    verdict: Result<(), Why>,
    wait: Duration,
    sync: SyncFn,
    gate: &Gate,
) -> bool {
    let row = |verdict: Result<(), Why>| {
        let (decision, (rule, code)) = words(verdict);
        let mut row = call.to_vec();
        row.push(("decision", s(decision)));
        row.push(("rule", s(rule)));
        row.push(("code", s(code)));
        row
    };
    let mut begun = false;
    let go = || {
        begun = gate.commit();
        begun
    };
    if run_row(users, id, "call", row(verdict), wait, sync, go).is_ok() {
        return true;
    }
    if begun && verdict.is_ok() {
        let after = row(Err(("SU-20", "unsynced")));
        // The call is denied with or without this row.
        let _ = run_row(users, id, "call", after, wait, sync, || true);
    }
    false
}

/// The decision, rule and code of a row.
fn words(verdict: Result<(), Why>) -> (&'static str, Why) {
    match verdict {
        Ok(()) => ("allow", ("SU-19", "allowed")),
        Err(why) => ("deny", why),
    }
}

/// The hash of `json.dumps(tool_input)`, keys in the order they came.
fn input_hash(call: &PyValue) -> String {
    let input = get(call, "tool_input").unwrap_or(&PyValue::Null);
    sha256_hex(dumps(input, None, true).as_bytes())
}

/// Why: every condition of an allowed call in one place, in the plan's order.
/// What: the first condition that fails, as rule and code. In state `checking`
/// a call that meets them all is still refused, with the code `checking`.
/// Test: the denials in `tests/secondary_run_tool.rs`.
fn judge(call: &PyValue, rec: &Record, users: &Path, now: Stamp) -> Result<(), Why> {
    let text = |v: Option<&PyValue>| match v {
        Some(PyValue::Str(t)) => Some(t.clone()),
        _ => None,
    };
    let input = get(call, "tool_input");
    let (Some(session), Some(tool), Some(PyValue::Dict(_))) = (
        text(get(call, "session_id")),
        text(get(call, "tool_name")),
        input,
    ) else {
        return Err(("SU-20", "input"));
    };
    rec.live(&session, now)?;
    let sender = Some(rec.sender_id.as_str());
    let user =
        match_sender(users, sender, &rec.channel, &rec.space).map_err(|_| ("SU-20", "registry"))?;
    if user.as_ref() != Some(&rec.user) {
        return Err(("SU-20", "user"));
    }
    if burst_denies(users, &rec.user, "").is_some() {
        return Err(("SU-22", "suspended"));
    }
    if tool != "Read" {
        return Err(("SU-19", "tool"));
    }
    let path = input.and_then(|i| text(get(i, "file_path")));
    listed_file(rec, path.as_deref())?;
    if rec.state == State::Checking {
        return Err(("SU-20", "checking"));
    }
    Ok(())
}

/// `path` is exactly one of the record's files in the run folder, and still
/// has the recorded content.
fn listed_file(rec: &Record, path: Option<&str>) -> Result<(), Why> {
    rec.real_run_dir().map_err(|_| ("SU-20", "run_dir"))?;
    let path = path.ok_or(("SU-19", "path"))?;
    // Text, not `Path`: `Path` reads `a//b` and `a/./b` as `a/b`.
    let file = rec
        .files
        .iter()
        .find(|f| format!("{}/{}", rec.run_dir, f.name) == path)
        .ok_or(("SU-19", "path"))?;
    let bytes = record::read_plain(Path::new(path)).map_err(|_| ("SU-19", "file"))?;
    if sha256_hex(&bytes) != file.sha256 {
        return Err(("SU-19", "changed"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secondary::pyerr::PyErr;

    fn failing(_: &std::fs::File, _: &Path) -> Result<(), PyErr> {
        Err(PyErr::value("invented"))
    }

    /// The decision and code of each row after one `last_row`.
    fn rows(verdict: Result<(), Why>, sync: SyncFn, gate: &Gate) -> (bool, Vec<[String; 3]>) {
        let dir = tempfile::tempdir().unwrap();
        let state = record::state_dir(dir.path(), "r1");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(state.join("guard.jsonl"), "").unwrap();
        let call = [("tool_use_id", s("toolu_1"))];
        let wait = Duration::from_secs(60);
        let done = last_row(dir.path(), "r1", &call, verdict, wait, sync, gate);
        let text = std::fs::read_to_string(state.join("guard.jsonl")).unwrap();
        let field = |v: &serde_json::Value, k: &str| v[k].as_str().unwrap().to_owned();
        let rows = text.lines().map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).unwrap();
            ["decision", "code", "tool_use_id"].map(|k| field(&v, k))
        });
        (done, rows.collect())
    }

    #[test]
    fn an_allow_row_that_cannot_be_synced_is_followed_by_a_deny_row() {
        let row = |d: &str, c: &str| [d, c, "toolu_1"].map(str::to_owned);
        let allow = row("allow", "allowed");
        assert_eq!(
            rows(Ok(()), failing, &Gate::default()),
            (false, vec![allow.clone(), row("deny", "unsynced")])
        );
        // The controls: a good sync, and a denial, need no second row.
        assert_eq!(rows(Ok(()), fsync, &Gate::default()), (true, vec![allow]));
        assert_eq!(
            rows(Err(("SU-19", "path")), failing, &Gate::default()),
            (false, vec![row("deny", "path")])
        );
        // After the time limit there is no row at all.
        let late = Gate::default();
        assert!(late.close());
        assert_eq!(rows(Ok(()), fsync, &late), (false, Vec::new()));
    }
}
