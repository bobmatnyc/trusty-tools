//! #10063 PR 1: counts come from `tally` only, and an unreadable store is an
//! error, never a zero (DOC-82 LDG-5.7, #10063 AC 6). The expected strings
//! are `dashboard-db.py`'s output on the same documents with the same clock.

mod common;

use std::fs;

use common::no_secret;
use serde_json::json;
use trusty_architect::dashboard::{
    DashError, FooterLinks, Format, Store, footer, tally, tally_line,
};

type R = Result<(), Box<dyn std::error::Error>>;

/// 2026-10-21T10:00:00Z.
const NOW: f64 = 1_792_576_800.0;

fn links() -> FooterLinks {
    FooterLinks {
        local: "L".into(),
        tailnet: "T".into(),
        ..FooterLinks::default()
    }
}

/// The prototype footer test's mixed store, plus two open questions.
fn mixed(store: &Store) -> Result<(), DashError> {
    for (id, data) in [
        ("D01", json!({"kind": "question", "status": "open"})),
        (
            "D02",
            json!({"kind": "question", "status": "open", "parked": {"until": "2999-01-01"}}),
        ),
        ("A01", json!({"kind": "action", "status": "open"})),
        (
            "T01",
            json!({"kind": "task", "status": "open", "run_start": "2000-01-01", "run_end": "2999-01-01"}),
        ),
        ("D03", json!({"kind": "question", "status": "answered"})),
        ("D04", json!({"kind": "question", "status": "done"})),
    ] {
        store.set("items", id, data, None)?;
    }
    for (id, status) in [("Q01", "open"), ("Q02", "open"), ("Q03", "cleared")] {
        store.set("questions", id, json!({"status": status}), None)?;
    }
    Ok(())
}

#[test]
fn tally_counts_kinds_parked_running_and_waiting() -> R {
    for format in [Format::Dir, Format::Jsonl] {
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path(), format).with_secret_scan(no_secret);
        mixed(&store)?;
        let t = tally(&store, NOW)?;
        // #12029 P2e: the frozen tally adds `decisions` and `blockers`.
        assert_eq!(
            serde_json::to_value(&t)?,
            json!({"open": 3, "questions": 1, "actions": 1, "tasks": 1, "answered_unrelayed": 1,
                   "parked": 1, "decisions": 1, "blockers": 0, "running": 1, "answers_waiting": 2})
        );
        let one = Store::new(tmp.path().join("one"), format).with_secret_scan(no_secret);
        one.set(
            "items",
            "A01",
            json!({"kind": "action", "status": "open"}),
            None,
        )?;
        let t1 = tally(&one, NOW)?;
        // #12029 P2g: the frozen `dashboard-db.py` line names decisions and blockers only.
        assert_eq!(tally_line(&t1), "0 decisions, 0 blockers");
        assert!(serde_json::to_value(&t1)?.get("answers_waiting").is_none());
    }
    Ok(())
}

#[test]
fn footer_equals_tally_line() -> R {
    for format in [Format::Dir, Format::Jsonl] {
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path(), format).with_secret_scan(no_secret);
        mixed(&store)?;
        let f = footer(&store, NOW, &links())?;
        assert_eq!(
            f.footer,
            "Dashboard: [local](L) \u{b7} [tail](T) \u{2014} 1 decisions, 0 blockers"
        );
        assert_eq!(f.reminders, "");
        assert_eq!(f.tally, tally(&store, NOW)?);
        assert!(f.footer.ends_with(&tally_line(&f.tally)));
        assert_eq!(footer(&store, NOW, &links())?, f, "footer is deterministic");
    }
    Ok(())
}

/// #12029 P2e: `tally_corpus.json` through the live count path follows
/// `dashboard-db.py tally` (derive.tally + running + answers_waiting):
/// canaries skipped, a `decision` counted as a question, relayed answers left
/// out, and the `decisions`, `blockers` and `interactive` keys in Python's
/// order. #14221: an interactive `D` item is answered, any other interactive
/// item is open; the counts below follow that rule and are not a recording.
#[test]
fn tally_follows_the_python_rule_for_canaries_interactive_decisions_and_relays() -> R {
    let corpus: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/dashboard/tally_corpus.json"))?;
    let tmp = tempfile::tempdir()?;
    let store = Store::new(tmp.path(), Format::Dir).with_secret_scan(no_secret);
    for (coll, docs) in corpus.as_object().ok_or("corpus")? {
        for (id, data) in docs.as_object().ok_or("docs")? {
            store.set(coll, id, data.clone(), None)?;
        }
    }
    let t = tally(&store, 1_795_784_400.0)?;
    let reply = trusty_architect::dashboard::verbs::Reply::Tally(t.clone(), true);
    assert_eq!(
        trusty_architect::dashboard::verbs::render(&reply),
        "{\n  \"open\": 6,\n  \"questions\": 2,\n  \"actions\": 3,\n  \"tasks\": 1,\n  \
         \"answered_unrelayed\": 2,\n  \"parked\": 2,\n  \"decisions\": 2,\n  \"blockers\": 2,\n  \
         \"interactive\": 2,\n  \"running\": 1,\n  \"answers_waiting\": 1\n}\n"
    );
    assert_eq!(tally_line(&t), "2 decisions, 2 blockers");
    Ok(())
}

/// #12029 P2g: the frozen footer's questions part and reminders line. Two
/// interactive items wait: `questions: 2`, linked when the caller has the
/// questions session's URL; no tailnet URL drops the tail link; the
/// reminders line is the second line `render` prints.
#[test]
fn footer_links_the_questions_part_and_carries_the_reminders_line() -> R {
    let tmp = tempfile::tempdir()?;
    let store = Store::new(tmp.path(), Format::Dir).with_secret_scan(no_secret);
    for (id, data) in [
        ("D01", json!({"kind": "decision", "status": "interactive"})),
        ("D02", json!({"kind": "decision", "status": "interactive"})),
        ("B01", json!({"kind": "blocker", "status": "open"})),
    ] {
        store.set("items", id, data, None)?;
    }
    let plain = footer(&store, NOW, &links())?;
    assert_eq!(
        plain.footer,
        "Dashboard: [local](L) \u{b7} [tail](T) \u{2014} 0 decisions, 1 blockers \u{b7} questions: 2"
    );
    let linked = FooterLinks {
        local: "L".into(),
        tailnet: String::new(),
        questions_url: Some("https://claude.ai/code/session_SampleQna".into()),
        reminders: "Reminders (ack): s-T01#1 check".into(),
    };
    let f = footer(&store, NOW, &linked)?;
    assert_eq!(
        f.footer,
        "Dashboard: [local](L) \u{2014} 0 decisions, 1 blockers \u{b7} \
         [questions: 2](https://claude.ai/code/session_SampleQna)"
    );
    use trusty_architect::dashboard::verbs::{Reply, render};
    assert_eq!(
        render(&Reply::Footer(f.clone(), false)),
        format!("{}\nReminders (ack): s-T01#1 check\n", f.footer)
    );
    assert!(
        render(&Reply::Footer(f, true))
            .ends_with("\"reminders\": \"Reminders (ack): s-T01#1 check\"\n}\n")
    );
    assert_eq!(
        trusty_architect::dashboard::questions_part(0, Some("u")),
        ""
    );
    Ok(())
}

#[test]
fn unreadable_store_is_error_not_zero() -> R {
    let tmp = tempfile::tempdir()?;
    let missing = Store::new(tmp.path().join("missing"), Format::Dir);
    assert!(matches!(tally(&missing, NOW), Err(DashError::Io { .. })));
    assert!(footer(&missing, NOW, &links()).is_err());
    let file_root = tmp.path().join("file");
    fs::write(&file_root, "not a directory")?;
    assert!(tally(&Store::new(&file_root, Format::Jsonl), NOW).is_err());

    for format in [Format::Dir, Format::Jsonl] {
        let root = tmp.path().join(format.to_string());
        let store = Store::new(&root, format).with_secret_scan(no_secret);
        mixed(&store)?;
        let path = match format {
            Format::Dir => root.join("items/D01.json"),
            Format::Jsonl => root.join("items.jsonl"),
        };
        fs::write(&path, "{not json")?;
        assert!(
            matches!(tally(&store, NOW), Err(DashError::Corrupt { .. })),
            "{format}"
        );
        assert!(footer(&store, NOW, &links()).is_err(), "{format}");
        let other = match format {
            Format::Dir => Format::Jsonl,
            Format::Jsonl => Format::Dir,
        };
        let wrong = Store::new(&root, other);
        assert!(
            matches!(tally(&wrong, NOW), Err(DashError::WrongFormat(_))),
            "{format} read as {other}"
        );
    }
    Ok(())
}
