//! The per-instance turn log (#11650).
//!
//! Test: this module IS the test surface.

use super::instance;
use crate::ask::{AskError, TURN_LOG_FILE, TurnLog, TurnRecord, replay_window};

#[test]
fn an_absent_log_is_empty() {
    let tmp = tempfile::tempdir().unwrap();
    let log = TurnLog::for_home(&instance(&tmp));
    assert!(!log.path().exists());
    assert!(log.read().unwrap().is_empty());
}

#[test]
fn appended_turns_read_back_in_order() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let log = TurnLog::for_home(&home);
    assert_eq!(log.path(), home.stores_dir().join(TURN_LOG_FILE));

    let first = TurnRecord::now("q1", "a1");
    let second = TurnRecord::now("q2", "line one\nline two");
    log.append(&first).unwrap();
    let after_first = std::fs::read(log.path()).unwrap();
    log.append(&second).unwrap();

    assert_eq!(log.read().unwrap(), vec![first, second]);
    // Append only: the first line's bytes are unchanged.
    let after_second = std::fs::read(log.path()).unwrap();
    assert!(after_second.starts_with(&after_first));
    assert_eq!(
        std::fs::read_to_string(log.path()).unwrap().lines().count(),
        2
    );
}

#[test]
fn a_corrupt_line_is_a_typed_error() {
    let tmp = tempfile::tempdir().unwrap();
    let log = TurnLog::for_home(&instance(&tmp));
    log.append(&TurnRecord::now("q1", "a1")).unwrap();
    let good = std::fs::read_to_string(log.path()).unwrap();

    let cases = [
        (format!("{good}not json\n"), 2),
        (format!("{good}\n"), 2),
        (format!("{good}{}", good.trim_end()), 2),
        (good.replace("\"v\":1", "\"v\":2"), 1),
    ];
    for (body, line) in cases {
        std::fs::write(log.path(), &body).unwrap();
        match log.read() {
            Err(AskError::CorruptTurnLog { line: l, .. }) => assert_eq!(l, line, "{body:?}"),
            other => panic!("{body:?}: {other:?}"),
        }
        // Reading never repairs or truncates the file.
        assert_eq!(std::fs::read_to_string(log.path()).unwrap(), body);
    }
}

#[test]
fn the_replay_window_is_the_newest_suffix() {
    let turns: Vec<TurnRecord> = (0..10)
        .map(|i| TurnRecord::now(&format!("q{i}"), "aaaa"))
        .collect();
    // Turn cap: the last three.
    assert_eq!(replay_window(&turns, 3, usize::MAX), &turns[7..]);
    // Char cap: each turn is 6 chars, so 20 chars hold three.
    assert_eq!(replay_window(&turns, 100, 20), &turns[7..]);
    // A newest turn over the budget stops the window empty, never skipping it.
    let mut big = turns.clone();
    big.push(TurnRecord::now("q", &"x".repeat(50)));
    assert!(replay_window(&big, 100, 20).is_empty());
    // Zero limits replay nothing; a short log is replayed whole.
    assert!(replay_window(&turns, 0, usize::MAX).is_empty());
    assert!(replay_window(&turns, 100, 0).is_empty());
    assert_eq!(replay_window(&turns, 100, usize::MAX), &turns[..]);
}

/// #11650 item 2: `load` moves a corrupt last line aside and reports it.
#[test]
fn a_corrupt_last_line_is_quarantined() {
    let tmp = tempfile::tempdir().unwrap();
    let log = TurnLog::for_home(&instance(&tmp));
    log.append(&TurnRecord::now("q1", "a1")).unwrap();
    let good = std::fs::read(log.path()).unwrap();

    let tails: [&[u8]; 4] = [b"{not json\n", b"{\"v\":1", b"\n", b"\xff\xfe\n"];
    for tail in tails {
        let mut body = good.clone();
        body.extend_from_slice(tail);
        std::fs::write(log.path(), &body).unwrap();
        let loaded = log.load().unwrap();
        assert_eq!(loaded.turns.len(), 1, "{tail:?}");
        let recovery = loaded.recovered.expect("a recovery is reported");
        assert_eq!(recovery.line, 2);
        assert_eq!(recovery.bytes, tail.len());
        assert_eq!(std::fs::read(&recovery.quarantine).unwrap(), tail);
        // Truncated to the good prefix; a strict read now passes.
        assert_eq!(std::fs::read(log.path()).unwrap(), good);
        assert_eq!(log.read().unwrap().len(), 1);
        // A second load has nothing to recover.
        assert!(log.load().unwrap().recovered.is_none());
    }
}

/// #11650 item 2: only the last line is recovered; anything else still fails
/// and leaves the file alone.
#[test]
fn mid_file_corruption_is_not_recovered() {
    let tmp = tempfile::tempdir().unwrap();
    let log = TurnLog::for_home(&instance(&tmp));
    log.append(&TurnRecord::now("q1", "a1")).unwrap();
    let good = std::fs::read_to_string(log.path()).unwrap();

    let cases = [
        (format!("{good}not json\n{good}"), 2),
        (good.replace("\"v\":1", "\"v\":2"), 1),
    ];
    for (body, line) in cases {
        std::fs::write(log.path(), &body).unwrap();
        match log.load() {
            Err(AskError::CorruptTurnLog { line: l, .. }) => assert_eq!(l, line, "{body:?}"),
            other => panic!("{body:?}: {other:?}"),
        }
        assert_eq!(std::fs::read_to_string(log.path()).unwrap(), body);
    }
}

/// #13112: `asked_at` is written and read back unchanged.
#[test]
fn a_record_with_asked_at_round_trips() {
    let tmp = tempfile::tempdir().unwrap();
    let log = TurnLog::for_home(&instance(&tmp));
    let record = TurnRecord::now("q1", "a1").with_asked_at("2026-12-09T04:59:00+00:00".into());
    log.append(&record).unwrap();
    let line = std::fs::read_to_string(log.path()).unwrap();
    assert!(
        line.contains(r#""asked_at":"2026-12-09T04:59:00+00:00""#),
        "{line}"
    );
    let read = log.read().unwrap();
    assert_eq!(read, vec![record]);
    assert_eq!(
        read[0].asked_at.as_deref(),
        Some("2026-12-09T04:59:00+00:00")
    );
}

/// #13112: a line written before `asked_at` existed still reads, without one.
#[test]
fn a_line_without_asked_at_still_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let log = TurnLog::for_home(&home);
    std::fs::create_dir_all(home.stores_dir()).unwrap();
    std::fs::write(
        log.path(),
        "{\"v\":1,\"at\":\"2026-12-01T10:00:00+00:00\",\"question\":\"q\",\"answer\":\"a\"}\n",
    )
    .unwrap();
    let turns = log.load().unwrap().turns;
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].at, "2026-12-01T10:00:00+00:00");
    assert_eq!(turns[0].asked_at, None);
}

/// #13138: a line written before `origin` existed still reads (no origin), a
/// record with one round-trips as its wire name, and an origin this build
/// does not know reads as `unknown` rather than failing the log.
#[test]
fn a_line_without_origin_still_reads_and_one_with_it_round_trips() {
    use crate::ask::AskOrigin;
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let log = TurnLog::for_home(&home);
    std::fs::create_dir_all(home.stores_dir()).unwrap();
    std::fs::write(
        log.path(),
        "{\"v\":1,\"at\":\"2026-12-01T10:00:00+00:00\",\"question\":\"q\",\"answer\":\"a\"}\n\
         {\"v\":1,\"at\":\"2026-12-01T10:01:00+00:00\",\"question\":\"q\",\"answer\":\"a\",\"origin\":\"satellite\"}\n",
    )
    .unwrap();
    let old = log.load().unwrap().turns;
    assert_eq!(old.len(), 2);
    assert_eq!(old[0].origin, None);
    assert_eq!(old[1].origin, Some(AskOrigin::Unknown));

    let record = TurnRecord::now("q", "a").with_origin(Some(AskOrigin::Cli));
    log.append(&record).unwrap();
    let text = std::fs::read_to_string(log.path()).unwrap();
    assert!(text.ends_with(",\"origin\":\"cli\"}\n"), "{text}");
    let turns = log.load().unwrap().turns;
    assert_eq!(turns.last(), Some(&record));
}

/// #13140 AC2: a plain ask from the console's non-owner channel records
/// `chat` in the turn log, and an owner `ta ask` still records `cli`.
#[tokio::test]
async fn a_chat_origin_is_recorded_and_a_cli_ask_still_records_cli() {
    use std::sync::Arc;

    use super::{Scripted, empty_servers, text};
    use crate::ask::{AskEngine, AskOrigin};
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    for (question, origin) in [
        ("from the console", AskOrigin::Chat),
        ("from the terminal", AskOrigin::Cli),
    ] {
        let answer = AskEngine::new(home.clone(), Arc::new(Scripted::new(vec![text("ok")])))
            .with_mcp_config(empty_servers(&tmp))
            .with_origin(Some(origin))
            .ask(question)
            .await
            .expect("the ask answers");
        assert!(!answer.trim().is_empty(), "{origin:?}: no answer");
    }
    let turns = TurnLog::for_home(&home).read().unwrap();
    let recorded: Vec<_> = turns
        .iter()
        .map(|t| (t.question.as_str(), t.origin))
        .collect();
    assert_eq!(
        recorded,
        [
            ("from the console", Some(AskOrigin::Chat)),
            ("from the terminal", Some(AskOrigin::Cli)),
        ]
    );
    let raw = std::fs::read_to_string(TurnLog::for_home(&home).path()).unwrap();
    assert!(raw.contains(",\"origin\":\"chat\"}\n"), "{raw}");
}

/// See #12453 R2: a reconciliation could not name its turn because every
/// `ask-turns.jsonl` line had no `turn_id` (read back as `null`). Each new
/// line carries a non-empty one, distinct per turn.
#[test]
fn every_new_record_carries_a_distinct_turn_id() {
    let tmp = tempfile::tempdir().unwrap();
    let log = TurnLog::for_home(&instance(&tmp));
    log.append(&TurnRecord::now("q1", "a1")).unwrap();
    log.append(&TurnRecord::now("q2", "a2")).unwrap();
    let text = std::fs::read_to_string(log.path()).unwrap();
    let ids: Vec<String> = text
        .lines()
        .map(|line| {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            let id = value["turn_id"].as_str().unwrap_or_default().to_string();
            assert!(!id.is_empty(), "no turn_id: {line}");
            id
        })
        .collect();
    assert_eq!(ids.len(), 2, "{text}");
    assert_ne!(ids[0], ids[1], "{text}");
}

/// See #12453 R2: lines written before `turn_id` existed, without it or with
/// an explicit `null`, still read; the strict reader is not tightened.
#[test]
fn a_line_with_a_null_or_absent_turn_id_still_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let log = TurnLog::for_home(&home);
    std::fs::create_dir_all(home.stores_dir()).unwrap();
    std::fs::write(
        log.path(),
        "{\"v\":1,\"at\":\"2026-12-01T10:00:00+00:00\",\"question\":\"q0\",\"answer\":\"a\"}\n\
         {\"v\":1,\"at\":\"2026-12-01T10:01:00+00:00\",\"question\":\"q1\",\"answer\":\"a\",\"turn_id\":null}\n",
    )
    .unwrap();
    let turns = log.read().expect("old lines read");
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[1].question, "q1");
    for turn in &turns {
        let value = serde_json::to_value(turn).unwrap();
        assert!(value["turn_id"].is_null(), "{value}");
    }
}

/// #13225: stored turns replay without the window's naming request and
/// without their closing `thread-name:` line, including lines logged before
/// the fix; the new question keeps its naming request, so a window turn is
/// still asked for its name.
#[test]
fn replay_drops_the_naming_request_and_name_line() {
    use crate::ask::owner_turns::WINDOW_NAME_REQUEST;
    use crate::ask::turn_log::replay;
    // Two old-format window turns: the first seeds the transcript, the
    // second goes through the loop over the rest.
    let turns = [
        TurnRecord::now(
            &format!("Plan the review{WINDOW_NAME_REQUEST}"),
            "Here is a plan.\n\nthread-name: Review plan",
        ),
        TurnRecord::now(
            &format!("Move it to Friday{WINDOW_NAME_REQUEST}"),
            "Moved.\n\n**thread-name:** Review plan\n",
        ),
        TurnRecord::now("A plain question", "A plain answer."),
    ];
    let current = format!("And the agenda?{WINDOW_NAME_REQUEST}");
    let messages = replay("system", &turns, &current).messages();
    let texts: Vec<String> = messages
        .iter()
        .map(|m| m.content.clone().unwrap_or_default())
        .collect();
    assert_eq!(
        texts,
        [
            "system",
            "Plan the review",
            "Here is a plan.",
            "Move it to Friday",
            "Moved.",
            "A plain question",
            "A plain answer.",
            current.as_str(),
        ]
    );
}

/// #14330: a turn without files writes no `attachments` key, and a line
/// written before the field existed still reads; one with files round-trips.
#[test]
fn a_line_without_attachments_keeps_its_bytes() {
    use crate::ask::attachments_input::AttachmentNote;
    let plain = serde_json::to_string(&TurnRecord::now("q", "a")).unwrap();
    assert!(!plain.contains("attachments"), "{plain}");
    let old = r#"{"v":1,"at":"2026-12-01T00:00:00+00:00","question":"q","answer":"a"}"#;
    let read: TurnRecord = serde_json::from_str(old).unwrap();
    assert!(read.attachments.is_empty());
    let with = TurnRecord::now("q", "a").with_attachments(vec![AttachmentNote {
        name: "a.txt".into(),
        media_type: "text/plain".into(),
        bytes: 3,
    }]);
    let line = serde_json::to_string(&with).unwrap();
    assert_eq!(serde_json::from_str::<TurnRecord>(&line).unwrap(), with);
}
