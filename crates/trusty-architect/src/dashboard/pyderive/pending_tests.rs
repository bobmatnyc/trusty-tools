//! The answer-note rule of `pending` (#12029 P2g).

use super::PySnap;
use super::pending::{pending, with_note};
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::get;
use crate::tasks::store_read::PyDoc;

fn snap(items: &[(&str, &str)]) -> PySnap {
    let docs = items
        .iter()
        .map(|(id, body)| PyDoc {
            id: (*id).to_owned(),
            version: 1,
            data: loads(body).unwrap_or(PyValue::Null),
        })
        .collect();
    PySnap::from([("items".to_owned(), docs)])
}

fn texts(s: &PySnap) -> Vec<String> {
    pending(s, 1_795_784_400.0)
        .iter()
        .map(|e| match get(e, "text") {
            Some(PyValue::Str(t)) => t.clone(),
            other => format!("{other:?}"),
        })
        .collect()
}

/// A cancelled duplicate noted `Merged into <id>` raises no event; other
/// cancelled notes still do, and a `wont_do` item keeps the old prefixes.
// #12294 C4a: architect bade80e648, the frozen
// `test_merged_duplicate_cancel_is_quiet_other_cancels_still_alert` (T70-T73).
#[test]
fn merged_duplicate_cancel_raises_no_event() {
    let s = snap(&[
        (
            "T70",
            r#"{"status": "cancelled", "cancelled_at": "2026-12-09T03:00:00Z", "answer_note": "Merged into T6z"}"#,
        ),
        (
            "T71",
            r#"{"status": "cancelled", "cancelled_at": "2026-12-09T03:01:00Z", "answer_note": "Owner dropped it"}"#,
        ),
        (
            "T72",
            r#"{"status": "cancelled", "cancelled_at": "2026-12-09T03:02:00Z", "answer_note": "Acknowledged 03:05Z: closed."}"#,
        ),
        (
            "T73",
            r#"{"status": "cancelled", "cancelled_at": "2026-12-09T03:03:00Z"}"#,
        ),
        (
            "T74",
            r#"{"status": "wont_do", "answer_note": "Merged into T6z"}"#,
        ),
    ]);
    let ids: Vec<String> = pending(&s, 1_795_784_400.0)
        .iter()
        .map(|e| match get(e, "id") {
            Some(PyValue::Str(t)) => t.clone(),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(ids, ["T71", "T73", "T74"]);
}

/// An answered item and an Architect Do item both carry `: <note>`, trimmed;
/// a blank or non-string note adds nothing.
#[test]
fn answered_text_carries_the_trimmed_answer_note() {
    let s = snap(&[
        (
            "D01",
            r#"{"status": "answered", "answer": "Other", "answer_note": "  ship the small one "}"#,
        ),
        (
            "D02",
            r#"{"status": "answered", "answer": "Architect Do", "answer_note": "via the PM", "task": "il-1", "session": "s"}"#,
        ),
        (
            "D03",
            r#"{"status": "answered", "answer": "Yes", "answer_note": " \t "}"#,
        ),
        (
            "D04",
            r#"{"status": "answered", "answer": "No", "answer_note": 7}"#,
        ),
        ("D05", r#"{"status": "answered", "answer": "Architect Do"}"#),
    ]);
    assert_eq!(
        texts(&s),
        [
            "Other: ship the small one",
            "Architect Do: via the PM",
            "Yes",
            "No",
            "Architect Do (needs target resolution)",
        ]
    );
    assert_eq!(with_note("A".into(), None), "A");
}
