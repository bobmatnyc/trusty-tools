//! The remind port's arms (#12029 P2i): one batch per snooze (AC3), the body
//! checks (AC4), the conflict and the escaping timeout.

use super::{BAD_BODY, check_body, id_ok, post};
use crate::dashboard::pyadd::Reply;
use crate::dashboard::pyadd::cases::Scripted;
use crate::pyjson_load::{PyValue, loads};

const NOW: f64 = 1_795_784_400.0;

const STATE: &str = r#"{"rc": 0, "state": {"tasks": [{"id": "tt-T01", "reminders": [
  {"n": 1, "at": "2026-11-28T09:00Z", "note": "call", "state": "fired", "every": "2d"},
  {"n": 2, "at": "2026-11-20T09:00Z", "note": "gone", "state": "done"}]}]}}"#;

fn v(text: &str) -> PyValue {
    match loads(text) {
        Ok(v) => v,
        Err(e) => panic!("bad test JSON: {}", e.py_str()),
    }
}

/// AC3: a snooze reads the state once and writes both ops in one `datg batch`.
#[test]
fn snooze_is_one_batch_call() {
    let l = Scripted::new(vec![
        v(STATE),
        v(r#"{"rc": 0, "stdout": "tt-T01, tt-T01\n"}"#),
    ]);
    let body = v(r#"{"id": "tt-T01", "n": 1, "action": "snooze", "minutes": 30}"#);
    let got = post(&l, "il", &body, NOW);
    let want =
        v(r#"{"ok": true, "id": "tt-T01", "n": 1, "action": "snooze", "at": "2026-11-27T13:30Z"}"#);
    assert_eq!(got, Reply::Sent(200, want));
    let lines = l.lines.borrow();
    assert_eq!(
        *lines,
        [
            r#"datg ["--project", "il", "show"]"#,
            r#"datg ["--project", "il", "batch"]"#,
            r#"stdin [{"op": "remind_done", "id": "tt-T01", "n": 1, "end": true}, {"op": "remind", "id": "tt-T01", "at": "2026-11-27T13:30Z", "every": "2d", "note": "call"}]"#,
        ]
    );
}

/// AC4: `minutes` defaults to 60 only when the key is absent; an explicit
/// null, a bool, a float and a string are refused.
#[test]
fn an_explicit_null_minutes_is_refused_but_an_absent_one_is_60() {
    let ok = check_body(&v(r#"{"id": "tt-T01", "n": 1, "action": "snooze"}"#));
    assert_eq!(ok, Some(("tt-T01".into(), 1, "snooze".into(), 60)));
    for bad in ["null", "true", "60.0", "\"60\"", "4", "1441"] {
        let body = v(&format!(
            r#"{{"id": "tt-T01", "n": 1, "action": "snooze", "minutes": {bad}}}"#
        ));
        assert_eq!(check_body(&body), None, "{bad}");
    }
    for bad in ["true", "1.0", "\"1\"", "0", "1000", "null"] {
        let body = v(&format!(
            r#"{{"id": "tt-T01", "n": {bad}, "action": "done"}}"#
        ));
        assert_eq!(check_body(&body), None, "{bad}");
    }
    let l = Scripted::new(vec![]);
    let got = post(
        &l,
        "il",
        &v(r#"{"id": "tt-T01", "n": 1, "action": "done", "minutes": null}"#),
        NOW,
    );
    assert_eq!(got, Reply::Err(400, "bad_request", BAD_BODY.into()));
    assert!(l.lines.borrow().is_empty(), "a refused body reads nothing");
}

/// AC4: `ID_RE`'s `$` also matches before one final newline, never two.
#[test]
fn id_re_matches_before_a_final_newline() {
    for good in ["tt-T01", "abcdef-T0a1b", "tt-T01\n", "tt-T01x"] {
        assert!(id_ok(good), "{good:?}");
    }
    for bad in [
        "TT-T01",
        "t-T01",
        "abcdefg-T01",
        "tt-Tabcde",
        "tt-T01\n\n",
        "tt-t01",
        "tt-T0",
        "\u{e9}t-T01",
    ] {
        assert!(!id_ok(bad), "{bad:?}");
    }
}

/// Snoozing a done reminder is 409 and writes nothing; acking it is not refused.
#[test]
fn a_done_reminder_snooze_is_409_and_writes_nothing() {
    let l = Scripted::new(vec![v(STATE)]);
    let got = post(
        &l,
        "il",
        &v(r#"{"id": "tt-T01", "n": 2, "action": "snooze"}"#),
        NOW,
    );
    assert_eq!(
        got,
        Reply::Err(
            409,
            "conflict",
            "reminder #2 of tt-T01 is already done".into()
        )
    );
    assert_eq!(l.lines.borrow().len(), 1, "no batch call");
    let l = Scripted::new(vec![v(STATE), v(r#"{"rc": 0}"#)]);
    let got = post(
        &l,
        "il",
        &v(r#"{"id": "tt-T01", "n": 2, "action": "done"}"#),
        NOW,
    );
    assert!(matches!(got, Reply::Sent(200, _)), "{got:?}");
}

/// A `datg` timeout is not one of the handler's caught classes: it escapes
/// (the script's in-process write has no timeout; the port's call does).
#[test]
fn a_ledger_timeout_escapes_the_handler() {
    let l = Scripted::new(vec![v(STATE), v(r#"{"raise": "timeout"}"#)]);
    let got = post(
        &l,
        "il",
        &v(r#"{"id": "tt-T01", "n": 1, "action": "done"}"#),
        NOW,
    );
    let want =
        "TimeoutExpired: Command '['datg', '--project', 'il', 'batch']' timed out after 60 seconds";
    assert_eq!(got, Reply::Uncaught(want.into()));
    let l = Scripted::new(vec![v(
        r#"{"rc": 2, "stderr": "datg: state.json missing; run init\n"}"#,
    )]);
    let got = post(
        &l,
        "il",
        &v(r#"{"id": "tt-T01", "n": 1, "action": "done"}"#),
        NOW,
    );
    let want = "the reminder was not changed: state.json missing; run init";
    assert_eq!(got, Reply::Err(502, "write_failed", want.into()));
}
