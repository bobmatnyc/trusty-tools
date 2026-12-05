//! Tests for [`super`]: the prompt drawer, the refusal check and the ledger
//! (#9389).

use chrono::TimeZone as _;

use super::*;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 5, 9, 30, 0)
        .single()
        .expect("a valid instant")
}

fn ctx() -> PromptContext {
    PromptContext {
        project: Some("/repos/trusty-tools".into()),
        session_name: Some("tt-pm".into()),
        tmux: Some("tt-pm".into()),
        session_id: Some("abc-123".into()),
        transcript: Some("/t/abc-123.jsonl".into()),
    }
}

#[test]
fn the_drawer_carries_room_metadata_and_expiry() {
    let preceding = Preceding::Question("Ship it?".into());
    let params = remember_params("yes, ship it", &ctx(), &preceding, now());
    assert_eq!(params["palace"], PROMPT_PALACE);
    assert_eq!(params["room"], PROMPT_ROOM);
    assert_eq!(params["expires_at"], "2027-03-05T09:30:00Z");
    assert!(params.get("fact_key").is_none(), "{params}");
    assert_eq!(params["force"], true);
    let text = params["text"].as_str().expect("text");
    assert_eq!(
        text,
        "Human prompt. Project: /repos/trusty-tools. Session: tt-pm. Tmux: tt-pm. \
         At: 2026-12-05T09:30:00Z.\nPreceding question: Ship it?\n---\nyes, ship it"
    );
    let tags: Vec<&str> = params["tags"]
        .as_array()
        .expect("tags")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(
        tags,
        [
            "prompt-capture",
            "captured_at:2026-12-05T09:30:00Z",
            "project:trusty-tools",
            "tm_session:tt-pm",
            "tmux:tt-pm",
            "session_id:abc-123",
        ]
    );
}

#[test]
fn a_pointer_replaces_a_missing_question() {
    let known = Preceding::Pointer { offset: Some(4096) };
    let text = remember_params("go on", &ctx(), &known, now())["text"].to_string();
    assert!(
        text.contains("Transcript pointer: session abc-123 in /t/abc-123.jsonl at byte 4096"),
        "{text}"
    );
    let unread = Preceding::Pointer { offset: None };
    let bare = remember_params("go on", &PromptContext::default(), &unread, now());
    let text = bare["text"].as_str().expect("text");
    assert!(
        text.contains("Transcript pointer: session - in - at byte -"),
        "{text}"
    );
    assert_eq!(bare["tags"].as_array().map(Vec::len), Some(2));
}

/// Only a daemon error carries the refusal: the same text in a transport
/// error is not one. The daemon arms are driven through a fake socket in
/// `prompt_capture_hook_tests.rs` (`MemoryRpcError` has no public constructor).
#[test]
fn a_secret_refusal_is_told_from_other_errors() {
    assert!(!is_secret_refusal(&anyhow::anyhow!(
        "connect: no such file (likely secret/credential token)"
    )));
    assert!(!is_secret_refusal(&anyhow::anyhow!("palace not found")));
}

/// The marker is copied from trusty-memory's `FilterReject::PotentialSecret`
/// message; this fails if that text changes.
#[test]
fn the_secret_marker_matches_trusty_memorys_refusal_text() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../trusty-memory/src/engine/filter.rs");
    let source = std::fs::read_to_string(&path).expect("trusty-memory filter source");
    let flat: String = source
        .lines()
        .map(|l| l.trim().trim_end_matches('\\').trim())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(flat.contains(SECRET_REFUSAL_MARKER), "{}", path.display());
}

#[test]
fn outcomes_are_appended_and_counted() {
    let root = tempfile::tempdir().expect("root");
    assert_eq!(count_outcomes(root.path(), Outcome::Stored), 0);
    for outcome in [Outcome::Stored, Outcome::Refused, Outcome::Stored] {
        let row = OutcomeRow {
            at: now(),
            outcome,
            reason: None,
        };
        append_outcome(root.path(), &row).expect("append");
    }
    assert_eq!(count_outcomes(root.path(), Outcome::Stored), 2);
    assert_eq!(count_outcomes(root.path(), Outcome::Refused), 1);
    assert_eq!(count_outcomes(root.path(), Outcome::Failed), 0);
}
