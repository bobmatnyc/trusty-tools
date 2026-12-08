//! Parity of `tasks::track` with the frozen tracking scripts (#12292, W3d1).
//!
//! Every expected value was printed by Python 3.14 running the scripts
//! (`task_budget.py`, `task_events.py`, `task_movement.py`,
//! `task_progress.py`, `task_tokens.py`, `task_tag.py`, `track_events.py`,
//! `track_gh.py`) on the same synthetic fixtures; no real task text.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::Command;

use serde_json::{Value, json};
use trusty_architect::tasks::track::shadow::ShadowRoot;
use trusty_architect::tasks::track::{
    budget, events, events::Event, iso, movement, progress, progress::ProgressEvent, tag, tokens,
    track_events, track_gh,
};

/// `parse_ledger`'s answer.
type Tagged = Vec<(String, Event)>;
/// `stage_of`'s answer.
type Stage<'a> = (&'a str, i64, i64);

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("tasks-track-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("temp dir");
    d
}

fn set(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|s| (*s).to_owned()).collect()
}

fn pe(ts: f64, id: &str, task: &str, pct: Option<i64>) -> ProgressEvent {
    ProgressEvent {
        ts,
        id: id.to_owned(),
        task: task.to_owned(),
        pct,
    }
}

#[test]
fn find_tasks_matches_python() {
    let cases: [(&str, &[&str]); 9] = [
        ("Task: aq-T0b", &["aq-T0b"]),
        ("Task: aq-T0b@1120", &["aq-T0b"]),
        ("Task: T93", &["T93"]),
        ("Task: T9a3f", &["T9a3f"]),
        ("-Task: T93", &[]),
        ("Task:T93-", &[]),
        ("Task: abcdefghi-T00", &[]),
        ("Task: T93@1120", &[]),
        ("a Task: T93, Task: ab-Tlo", &["T93"]),
    ];
    for (text, want) in cases {
        assert_eq!(tag::find_tasks(text), want, "{text:?}");
    }
}

#[test]
fn epoch_matches_python() {
    let cases = [
        ("2026-11-20", Some(1_795_132_800)),
        ("2026-11-20T10:15", Some(1_795_169_700)),
        ("2026-11-20T10:15:30Z", Some(1_795_169_730)),
        ("2026-11-20T10:15:30.75+02:00", Some(1_795_162_530)),
        ("2026-11-20 10:15:30", Some(1_795_169_730)),
        ("x", None),
        ("", None),
        ("2026-11-20T10Z", Some(1_795_168_800)),
        ("2026-11-20T10:15:30.123456789Z", Some(1_795_169_730)),
    ];
    for (s, want) in cases {
        assert_eq!(iso::epoch(s), want, "{s:?}");
    }
}

#[test]
fn budget_matches_python() {
    let f: Vec<f64> = [-5, -2, -1, 0, 1, 2, 7]
        .into_iter()
        .map(budget::factor_for)
        .collect();
    assert_eq!(f, [2.0, 2.0, 1.5, 1.0, 0.8, 0.6, 0.6]);
    let g = |s: &str| Some(s.to_owned());
    let h: Vec<budget::HistoryRow> = vec![
        (100.0, g("G07"), 4_000_000.0),
        (200.0, g("G07"), 6_500_000.0),
        (300.0, g("G07"), 9_000_000.0),
        (400.0, g("G02"), 2_000_000.0),
        (500.0, None, 0.0),
        (900.0, g("G07"), 1e9),
    ];
    let seed = budget::seed_budget;
    assert_eq!(
        seed(Some("G07"), &h, Some(1000.0)),
        (7_750_000, "median of 4 closed tasks of goal G07".into())
    );
    assert_eq!(
        seed(Some("G07"), &h, Some(350.0)),
        (6_500_000, "median of 3 closed tasks of goal G07".into())
    );
    assert_eq!(
        seed(Some("G09"), &h, None),
        (6_500_000, "median of 5 closed tasks".into())
    );
    assert_eq!(
        seed(Some("G09"), &h[..2], None),
        (10_000_000, "default".into())
    );
    let small: Vec<budget::HistoryRow> = vec![
        (1.0, None, 2500.0),
        (2.0, None, 1499.0),
        (3.0, None, 500.0),
        (4.0, None, 2.5e3),
    ];
    assert_eq!(
        seed(None, &small, None),
        (2000, "median of 4 closed tasks".into())
    );

    let obs = [
        (("none", None, false), (0, "no tracked work yet")),
        (("working", Some(0.5), false), (3, "50% of steps done")),
        (("pr_open", Some(0.75), false), (4, "75% of steps done")),
        (
            ("pr_merged", Some(0.25), false),
            (4, "merged, live check pending"),
        ),
        (("weird", None, false), (0, "weird")),
        (("working", Some(0.125), false), (2, "no PR yet")),
        (("dispatched", Some(0.625), false), (3, "62% of steps done")),
        (("none", Some(0.1), true), (6, "closed")),
    ];
    for ((stage, frac, closed), (rank, text)) in obs {
        assert_eq!(
            budget::observed(stage, frac, closed),
            (rank, text.to_owned()),
            "{stage}"
        );
    }

    let series = [(36_000, 3e6), (39_600, 4e6), (43_200, 2.5e6), (46_800, 9e6)];
    let r = budget::replay("aq-T0b", &series, 10_000_000, |t| {
        budget::observed(if t < 43_200 { "working" } else { "pr_open" }, None, false)
    });
    let got: Vec<String> = r
        .adjustments
        .iter()
        .map(budget::Adjustment::to_json)
        .collect();
    assert_eq!(
        got,
        [
            r#"{"at": 39599, "checkpoint": 25, "factor": 1.0, "new": 10000000, "old": 10000000, "signal": "no PR yet", "spent": 3000000, "task": "aq-T0b"}"#,
            r#"{"at": 43199, "checkpoint": 50, "factor": 1.5, "new": 15000000, "old": 10000000, "signal": "no PR yet", "spent": 7000000, "task": "aq-T0b"}"#,
            r#"{"at": 46799, "checkpoint": 50, "factor": 1.0, "new": 15000000, "old": 15000000, "signal": "PR open, not merged", "spent": 9500000, "task": "aq-T0b"}"#,
            r#"{"at": 50399, "checkpoint": 100, "factor": 1.54, "new": 23125000, "old": 15000000, "signal": "PR open, not merged", "spent": 18500000, "task": "aq-T0b"}"#,
        ]
    );
    assert_eq!((r.budget, r.spent), (23_125_000, 18_500_000.0));
    let r2 = budget::replay("T93", &[(0, 5e7)], 1000, |_| {
        (0, "no tracked work yet".to_owned())
    });
    assert_eq!(
        r2.adjustments
            .iter()
            .map(budget::Adjustment::to_json)
            .collect::<Vec<_>>(),
        [
            r#"{"at": 3599, "checkpoint": 100, "factor": 200000.0, "new": 200000000, "old": 1000, "signal": "no tracked work yet", "spent": 50000000, "task": "T93"}"#
        ]
    );
    assert_eq!(r2.budget, 200_000_000);

    let pct = [
        (50.0, 100, false, 50),
        (150.0, 100, false, 99),
        (5.0, 0, false, 0),
        (5.0, 0, true, 100),
        (99.9, 100, false, 99),
    ];
    for (spent, b, closed, want) in pct {
        assert_eq!(budget::percent(spent, b, closed), want);
    }
}

#[test]
fn append_log_matches_python_bytes() {
    let d = tmp("budget-log");
    // #12292: the writer takes a trial root, never a bare path.
    let shadow = ShadowRoot::new(&d.join("u"));
    let p = shadow.budget_log();
    let a = budget::Adjustment {
        task: "a".into(),
        at: 5,
        checkpoint: 25,
        old: 1,
        new: 2,
        factor: 2.0,
        signal: "caf\u{e9} \"x\"".into(),
        spent: 3,
    };
    let b = budget::Adjustment {
        task: "b".into(),
        at: 1,
        checkpoint: 50,
        old: 1,
        new: 1,
        factor: 1.0,
        signal: "s".into(),
        spent: 3,
    };
    assert_eq!(
        budget::append_log(&[a.clone(), b.clone()], &shadow).expect("append"),
        2
    );
    let a6 = budget::Adjustment { at: 6, ..a.clone() };
    assert_eq!(budget::append_log(&[a, b, a6], &shadow).expect("append"), 1);
    let want = concat!(
        r#"{"at": 1, "checkpoint": 50, "factor": 1.0, "new": 1, "old": 1, "signal": "s", "spent": 3, "task": "b"}"#,
        "\n",
        r#"{"at": 5, "checkpoint": 25, "factor": 2.0, "new": 2, "old": 1, "signal": "caf\u00e9 \"x\"", "spent": 3, "task": "a"}"#,
        "\n",
        r#"{"at": 6, "checkpoint": 25, "factor": 2.0, "new": 2, "old": 1, "signal": "caf\u00e9 \"x\"", "spent": 3, "task": "a"}"#,
        "\n"
    );
    assert_eq!(std::fs::read_to_string(&p).expect("read"), want);
}

#[test]
fn progress_rules_match_python() {
    let steps: Vec<i64> = [
        None,
        Some(0),
        Some(10),
        Some(50),
        Some(85),
        Some(89),
        Some(90),
        Some(95),
    ]
    .into_iter()
    .map(progress::step)
    .collect();
    assert_eq!(steps, [4, 4, 14, 52, 86, 90, 90, 95]);
    let ex = [
        (None, 5, 5),
        (Some(40), 30, 40),
        (Some(40), 120, 99),
        (Some(10), 99, 99),
    ];
    for (cur, n, want) in ex {
        assert_eq!(progress::explicit(cur, n), want);
    }
    let mut pcts = BTreeMap::from([("aq-T0b".to_owned(), None), ("aq-T1c".to_owned(), Some(40))]);
    let mut seen = BTreeMap::from([("git:x:aq-T1c".to_owned(), 1.0)]);
    let ev = [
        pe(3.0, "msg:a:aq-T0b", "aq-T0b", None),
        pe(1.0, "git:x:aq-T1c", "aq-T1c", None),
        pe(2.0, "msg:b:aq-T1c", "aq-T1c", Some(95)),
        pe(2.0, "msg:a2:aq-T0b", "aq-T0b", Some(30)),
        pe(4.0, "msg:z:zz-T00", "zz-T00", None),
    ];
    let res = progress::apply_events(&mut pcts, &ev, &mut seen);
    assert_eq!(
        res,
        BTreeMap::from([
            ("aq-T0b".to_owned(), (None, 33, 2)),
            ("aq-T1c".to_owned(), (Some(40), 95, 1))
        ])
    );
    assert_eq!(
        pcts,
        BTreeMap::from([
            ("aq-T0b".to_owned(), Some(33)),
            ("aq-T1c".to_owned(), Some(95))
        ])
    );
    let seen: Vec<(String, f64)> = seen.into_iter().collect();
    assert_eq!(
        seen,
        [
            ("git:x:aq-T1c".to_owned(), 1.0),
            ("msg:a2:aq-T0b".to_owned(), 2.0),
            ("msg:a:aq-T0b".to_owned(), 3.0),
            ("msg:b:aq-T1c".to_owned(), 2.0),
        ]
    );
}

#[test]
fn line_events_match_python() {
    let txt = "Task: aq-T0b@1120 | done: x | pct: 45\nalso aq-T1c and xy-T12345 and aq-T0b@1121x\npct: 77 aq-T1c\nzz-Tab";
    let got = progress::line_events("msg", "k1", 5.0, txt, &set(&["aq-T0b", "aq-T1c", "zz-Tab"]));
    assert_eq!(
        got,
        [
            pe(5.0, "msg:k1:aq-T0b", "aq-T0b", Some(45)),
            pe(5.0, "msg:k1:aq-T1c", "aq-T1c", Some(77)),
            pe(5.0, "msg:k1:zz-Tab", "zz-Tab", None),
        ]
    );
    let txt2 = "fix: a_aq-T0b, (aq-T0b) Task: ab-Tzz9@1234 pct:7 pct: 1234 pct:\t12";
    let got = progress::line_events("git", "s", 1.0, txt2, &set(&["aq-T0b", "ab-Tzz9"]));
    assert_eq!(
        got,
        [
            pe(1.0, "git:s:aq-T0b", "aq-T0b", Some(7)),
            pe(1.0, "git:s:ab-Tzz9", "ab-Tzz9", Some(7))
        ]
    );
}

#[test]
fn inbox_and_ilio_events_match_python() {
    let d = tmp("inbox");
    let inbox = d.join("inbox");
    std::fs::create_dir_all(&inbox).expect("inbox");
    // The bytes Python's `json.dumps` wrote: a line with no id is keyed by
    // the sha1 of its raw text, so the spacing and key order matter.
    let mcp = concat!(
        r#"{"id": "m1", "ts": "2026-11-20T10:00:00Z", "text": "Task: aq-T0b@1120 | done: a | pct: 30"}"#,
        "\n",
        r#"{"ts": "2026-11-20 11:00:00.5", "text": "aq-T0b again"}"#,
        "\r\n",
        "not json\n",
        r#"{"id": 7, "ts": "2026-11-19T00:00:00", "text": "aq-T0b old"}"#,
        "\n"
    );
    std::fs::write(inbox.join("mcp-messages.jsonl"), mcp).expect("write");
    let pm = r#"{"ts": "2026-11-21T00:00:00", "text": "aq-T1c pct: 12"}"#;
    std::fs::write(inbox.join("pm-messages.jsonl"), pm).expect("write");
    let since = progress::py_epoch("2026-11-20T00:00:00").expect("since");
    let tids = set(&["aq-T0b", "aq-T1c"]);
    assert_eq!(
        progress::inbox_events(since, &tids, &inbox),
        [
            pe(1_795_168_800.0, "msg:m1:aq-T0b", "aq-T0b", Some(30)),
            pe(1_795_172_400.0, "msg:3ae2092d16be:aq-T0b", "aq-T0b", None),
            pe(
                1_795_219_200.0,
                "msg:e48371ed3aa6:aq-T1c",
                "aq-T1c",
                Some(12)
            ),
        ]
    );
    let rows = [
        json!({"ev": "update", "id": "aq-T0b", "t": "2026-11-20T10:15Z", "note": "did x"}),
        json!({"ev": "update", "id": "aq-T0b", "t": "2026-11-20T10:16:30Z", "note": "commit abc"}),
        json!({"ev": "update", "id": "aq-T0b", "t": "2026-11-20T10:17Z", "note": "pulse"}),
        json!({"ev": "open", "id": "aq-T0b", "t": "2026-11-20T10:18Z", "note": "x"}),
        json!({"ev": "update", "id": "aq-T1c", "t": "2026-11-20T10:19Z", "note": null}),
        json!({"ev": "update", "id": "aq-T1c", "t": "2026-11-19T10:19Z", "note": "old"}),
    ];
    let log = d.join("log.jsonl");
    std::fs::write(
        &log,
        rows.iter()
            .map(|r| r.to_string() + "\n")
            .collect::<String>(),
    )
    .expect("write");
    assert_eq!(
        progress::ilio_events(since, &tids, &log),
        [
            pe(
                1_795_169_700.0,
                "ilio:2026-11-20T10:15Z:aq-T0b:b504bc",
                "aq-T0b",
                None
            ),
            pe(
                1_795_169_940.0,
                "ilio:2026-11-20T10:19Z:aq-T1c:6eef66",
                "aq-T1c",
                None
            ),
        ]
    );
    assert!(progress::ilio_events(since, &tids, &d.join("absent.jsonl")).is_empty());
}

#[test]
fn token_rules_match_python() {
    assert_eq!(tokens::unit(&[10, 2, 4, 3, 100, 1]), 41.0);
    assert!((tokens::unit(&[1, 1, 1, 1, 1, 9]) - 9.35).abs() < 1e-12);
    let usage = [
        (
            json!({"input_tokens": 5, "output_tokens": 7, "cache_read_input_tokens": 11, "cache_creation_input_tokens": 20, "cache_creation": {"ephemeral_1h_input_tokens": 6}}),
            [5, 7, 14, 6, 11],
        ),
        (
            json!({"input_tokens": 5, "cache_creation_input_tokens": 3, "cache_creation": {"ephemeral_1h_input_tokens": 6}}),
            [5, 0, 0, 6, 0],
        ),
        (
            json!({"cache_creation": {"ephemeral_5m_input_tokens": 2, "ephemeral_1h_input_tokens": null}, "input_tokens": null}),
            [0, 0, 2, 0, 0],
        ),
        (json!({}), [0, 0, 0, 0, 0]),
    ];
    for (u, want) in usage {
        assert_eq!(tokens::usage_counts(&u), want, "{u}");
    }
    let eff: Vec<String> = [
        json!({"effort": "high"}),
        json!({"effort": "a|b"}),
        json!({"effort": ""}),
        json!({}),
        json!({"effort": 3}),
    ]
    .iter()
    .map(tokens::effort_of)
    .collect();
    assert_eq!(eff, ["high", "a/b", "unknown", "unknown", "unknown"]);
    let th: Vec<i64> = [
        json!({"output_tokens_details": {"thinking_tokens": 9}}),
        json!({"output_tokens_details": {"thinking_tokens": "9"}}),
        json!({}),
    ]
    .iter()
    .map(tokens::thinking_tokens)
    .collect();
    assert_eq!(th, [9, 0, 0]);
    let sk = |a: &str, b: &str, c: &str, e: &str| {
        (a.to_owned(), b.to_owned(), c.to_owned(), e.to_owned())
    };
    assert_eq!(
        tokens::split_key("2026-11-20T10|s1|aq-T0b|high"),
        sk("2026-11-20T10", "s1", "aq-T0b", "high")
    );
    assert_eq!(
        tokens::split_key("2026-11-20T10|s1|aq-T0b"),
        sk("2026-11-20T10", "s1", "aq-T0b", "unknown")
    );
    assert_eq!(
        tokens::split_key("2026-11-20T10|s1|a|b|low"),
        sk("2026-11-20T10", "s1", "a|b", "low")
    );
    assert_eq!(iso::hour_key(1_763_633_999), "2025-11-20T10");
    assert_eq!(iso::hour_key(1_763_634_000), "2025-11-20T10");
    assert_eq!(iso::hour_epoch("2026-11-20T10"), Some(1_795_168_800));
    assert_eq!(iso::hour_epoch("bad"), None);
    let prompts = [
        (
            json!({"type": "user", "message": {"content": "do it\nTask: aq-T0b@1120 and Task: T93"}}),
            Some("aq-T0b"),
        ),
        (
            json!({"type": "user", "isMeta": true, "message": {"content": "Task: aq-T0b"}}),
            None,
        ),
        (
            json!({"type": "user", "message": {"content": [{"type": "text", "text": "x"}, {"type": "text", "text": "Task: T9a"}]}}),
            Some("T9a"),
        ),
        (
            json!({"type": "user", "message": {"content": [{"type": "tool_result", "content": "Task: T9a"}]}}),
            None,
        ),
        (
            json!({"type": "user", "message": {"content": "xTask: T93 Task:T93a Task: T93@1 Task: aq-T0bc Task: T12345 Task:\tab-T1z@1234"}}),
            Some("T93a"),
        ),
    ];
    for (d, want) in prompts {
        assert_eq!(tokens::prompt_task(&d).as_deref(), want, "{d}");
    }
}

#[test]
fn parse_ledger_matches_python() {
    let ev = |at: i64, kind: &str, text: &str| {
        vec![("aq-T0b".to_owned(), Event::new(at, kind, "ledger:s1", text))]
    };
    let cases: [(&[u8], Tagged); 8] = [
        (
            br#"{"ev":"open","id":"aq-T0b","t":"2026-11-20T10:15Z","note":"start"}"#,
            ev(1_795_169_700, "ledger_open", "start"),
        ),
        (
            br#"{"ev":"done","id":"aq-T0b","t":"2026-11-20T11:15Z"}"#,
            ev(1_795_173_300, "ledger_done", ""),
        ),
        (
            br#"{"ev":"update","id":"T93","t":"2026-11-20T10:15Z"}"#,
            vec![],
        ),
        (
            br#"{"ev":"close","id":"aq-T0b","t":"2026-11-20T10:15Z"}"#,
            vec![],
        ),
        (br#"{"ev":"update","id":"aq-T0b","t":"bad"}"#, vec![]),
        (
            br#"{"ev":"update","id":"aq-T0b","t":"2026-11-20T10:15Z","note":5}"#,
            ev(1_795_169_700, "ledger_update", "5"),
        ),
        (b"[1]", vec![]),
        (b"nope", vec![]),
    ];
    for (line, want) in cases {
        assert_eq!(
            events::parse_ledger(line, "s1"),
            want,
            "{}",
            String::from_utf8_lossy(line)
        );
    }
}

#[test]
fn incarnation_floor_matches_python() {
    let e = |at: i64, kind: &str| Event::new(at, kind, "l", "");
    let evs = [
        e(1, "ledger_open"),
        e(2, "ledger_open"),
        e(3, "ledger_done"),
        e(4, "relay"),
        e(5, "ledger_open"),
    ];
    assert_eq!(events::incarnation_floor(&evs), Some(5));
    assert_eq!(events::incarnation_floor(&evs[..3]), Some(1));
    assert_eq!(events::incarnation_floor(&[]), None);
}

#[test]
fn stage_of_matches_python() {
    let t = |at: i64, kind: &str, text: &str| Event::new(at, kind, "x", text);
    let cases: Vec<(Vec<Event>, Stage<'_>)> = vec![
        (vec![], ("none", 0, 0)),
        (vec![t(1, "relay", "PR #123 merged")], ("dispatched", 10, 0)),
        (vec![t(1, "report", "opened PR #45")], ("pr_open", 50, 0)),
        (
            vec![t(1, "report", "PR #45 merged and deployed")],
            ("live_check", 90, 0),
        ),
        (
            vec![t(1, "report", "will be deployed once merged")],
            ("working", 25, 1),
        ),
        (
            vec![t(1, "report", "live check pending; PR 12 merged")],
            ("pr_merged", 75, 0),
        ),
        (
            vec![t(1, "report", "live-checked on staging")],
            ("live_check", 90, 0),
        ),
        (
            vec![t(1, "report", "not merged yet, pull request #9")],
            ("pr_open", 50, 0),
        ),
        (
            vec![t(1, "handback", "open the draft PR")],
            ("pr_open", 50, 0),
        ),
        (
            vec![
                t(1, "report", "work"),
                t(172_805, "log", "more"),
                t(172_809, "relay", "x"),
            ],
            ("working", 30, 2),
        ),
        (
            vec![t(1, "relay", "x"), t(5, "ledger_open", "PR #1 merged")],
            ("dispatched", 10, 0),
        ),
        (vec![t(1, "ledger_done", "")], ("ledger_closed", 95, 0)),
        (
            vec![t(1, "report", "Merged #77. Verified live")],
            ("live_check", 90, 0),
        ),
        (
            vec![t(1, "report", "the PRs 12 are up")],
            ("pr_open", 50, 0),
        ),
        (vec![t(1, "report", "drafted PRs")], ("working", 25, 1)),
        (
            vec![t(1, "report", "on production now")],
            ("live_check", 90, 0),
        ),
        (
            vec![t(1, "report", "awaiting it: merged #12")],
            ("pr_merged", 75, 0),
        ),
    ];
    for (evs, (stage, pct, days)) in cases {
        assert_eq!(
            movement::stage_of(&evs, false),
            (stage.to_owned(), pct, days),
            "{evs:?}"
        );
    }
    assert_eq!(
        movement::stage_of(&[t(1, "report", "x")], true),
        ("closed".to_owned(), 100, 0)
    );
}

#[test]
fn state_of_and_aliases_match_python() {
    assert_eq!(movement::state_of(None, 100, false), "stale");
    assert_eq!(movement::state_of(Some(100.0), 100, true), "moving");
    assert_eq!(movement::state_of(Some(0.0), 86_400, false), "moving");
    assert_eq!(movement::state_of(Some(0.0), 86_401, false), "quiet");
    assert_eq!(movement::state_of(Some(0.0), 259_200, true), "parked");
    assert_eq!(movement::state_of(Some(0.0), 259_201, false), "stale");
    // #12292 part 2: a fractional stamp, as `last_real_stamps` returns it.
    assert_eq!(movement::state_of(Some(0.5), 86_400, false), "moving");
    assert_eq!(movement::state_of(Some(0.5), 86_401, false), "quiet");
    assert_eq!(
        movement::aliases("T93", &json!({"il": "aq-T0b", "task": "T93"})),
        ["T93", "aq-T0b"]
    );
    assert_eq!(
        movement::aliases("x1", &json!({"il": "aq-T0b", "task": "bad"})),
        ["aq-T0b"]
    );
    assert_eq!(movement::aliases("T9a", &json!({"il": 5})), ["T9a"]);
}

fn gh_fixtures() -> (Vec<Value>, Vec<Value>) {
    let prs = vec![
        json!({"number": 5, "title": "feat: x", "body": "Task: aq-T0b@1120", "createdAt": "2026-11-19T00:00:00Z", "mergedAt": "2026-11-20T00:00:00Z", "closedAt": "2026-11-20T00:00:00Z", "headRefOid": "abc"}),
        json!({"number": 6, "title": "Task: T93 fix", "body": null, "createdAt": "2026-11-01T00:00:00Z", "mergedAt": null, "closedAt": "2026-11-19T01:00:00Z"}),
        json!({"number": 7, "title": "x", "body": "", "createdAt": "bad"}),
    ];
    let runs = vec![
        json!({"databaseId": 11, "status": "completed", "conclusion": "success", "displayTitle": "build", "headSha": "abc", "updatedAt": "2026-11-20T01:00:00Z"}),
        json!({"databaseId": 12, "status": "in_progress", "updatedAt": "2026-11-20T01:00:00Z"}),
        json!({"databaseId": 13, "status": "completed", "conclusion": null, "displayTitle": "Task: aq-T1c", "headSha": "zzz", "updatedAt": "2026-11-20T02:00:00Z"}),
        json!({"databaseId": 14, "status": "completed", "conclusion": "failure", "displayTitle": "x", "headSha": "zzz", "updatedAt": "2026-11-01T02:00:00Z"}),
    ];
    (prs, runs)
}

fn row(
    kind: &'static str,
    ts: f64,
    task: Option<&str>,
    src: &'static str,
    r: &str,
    m: &str,
) -> track_gh::Row {
    track_gh::Row {
        kind,
        ts,
        task: task.map(str::to_owned),
        src,
        reference: r.to_owned(),
        msg_id: m.to_owned(),
    }
}

#[test]
fn track_gh_rows_match_python() {
    let (prs, runs) = gh_fixtures();
    let now = 1_795_176_000.0;
    assert_eq!(
        track_gh::pr_rows("acme/widgets", &prs, now),
        [
            row(
                "pr",
                1_795_046_400.0,
                Some("aq-T0b@1120"),
                "stamp",
                "acme/widgets#5",
                "OPEN"
            ),
            row(
                "pr",
                1_795_132_800.0,
                Some("aq-T0b@1120"),
                "stamp",
                "acme/widgets#5",
                "MERGED"
            ),
            row(
                "pr",
                1_795_050_000.0,
                None,
                "inferred",
                "acme/widgets#6",
                "CLOSED"
            ),
        ]
    );
    let sha = BTreeMap::from([("abc".to_owned(), (Some("aq-T0b@1120".to_owned()), "stamp"))]);
    assert_eq!(
        track_gh::run_rows("acme/widgets", &runs, &sha, now),
        [
            row(
                "ci",
                1_795_136_400.0,
                Some("aq-T0b@1120"),
                "stamp",
                "acme/widgets@11",
                "success"
            ),
            row(
                "ci",
                1_795_140_000.0,
                Some("aq-T1c"),
                "inferred",
                "acme/widgets@13",
                "unknown"
            ),
        ]
    );
    assert_eq!(
        track_gh::task_of(&[None, Some(&json!("Task: aq-T0b"))]),
        (Some("aq-T0b".to_owned()), "inferred")
    );
    assert_eq!(
        track_gh::task_of(&[Some(&json!("x")), None]),
        (None, "inferred")
    );
}

#[test]
fn track_gh_sweep_matches_python() {
    let (prs, runs) = gh_fixtures();
    let now = 1_795_176_000.0;
    let fetch = |repo: &str, args: &[String]| -> Result<Vec<Value>, String> {
        if repo == "acme/broken" {
            return Err("gh exit 1".to_owned());
        }
        Ok(if args[0] == "pr" {
            prs.clone()
        } else {
            runs.clone()
        })
    };
    let mut calls = 0;
    let repos = ["acme/widgets".to_owned(), "acme/broken".to_owned()];
    let got = track_gh::sweep(
        &repos,
        now,
        &BTreeMap::new(),
        fetch,
        |r| {
            calls += 1;
            r.kind != "ci"
        },
        false,
    );
    assert_eq!(got, (3, vec!["acme/broken: gh exit 1".to_owned()]));
    assert_eq!(calls, 5);
    let dry = track_gh::sweep(&repos[..1], now, &BTreeMap::new(), fetch, |_| false, true);
    assert_eq!(dry, (5, vec![]));
}

const SCHEMA: &str = "CREATE TABLE events (eid INTEGER PRIMARY KEY, ts REAL NOT NULL, ingested REAL NOT NULL, kind TEXT NOT NULL, real INTEGER NOT NULL, task TEXT, msg_id TEXT NOT NULL DEFAULT '', ref TEXT NOT NULL DEFAULT '', session TEXT, src TEXT NOT NULL, UNIQUE(kind, ref, msg_id, ts));";

#[test]
fn track_events_reads_match_python() {
    let d = tmp("events");
    let db = d.join("tasks.db");
    let ins = |ts: &str, kind: &str, real: u8, task: &str, src: &str| {
        format!(
            "INSERT OR IGNORE INTO events (ts, ingested, kind, real, task, ref, src) VALUES ({ts}, 1.0, '{kind}', {real}, {task}, 'r', '{src}');"
        )
    };
    let sql = [
        SCHEMA.to_owned(),
        ins("1000.5", "commit", 1, "'aq-T0b@1120'", "stamp"),
        ins("2000.25", "commit", 1, "'aq-T0b@1121'", "stamp"),
        ins("1500.0", "pr", 1, "'aq-T1c'", "inferred"),
        ins("90000.0", "ci", 1, "'T93@1120'", "stamp"),
        ins("95000.0", "ci", 0, "'T93@1120'", "stamp"),
        ins("96000.0", "ci", 1, "NULL", "stamp"),
    ]
    .join("\n");
    let ok = Command::new("sqlite3")
        .arg(&db)
        .arg(sql)
        .status()
        .expect("sqlite3")
        .success();
    assert!(ok, "fixture database");
    let stamps: Vec<(String, f64)> = track_events::last_real_stamps(&db).into_iter().collect();
    assert_eq!(
        stamps,
        [("T93".to_owned(), 90_000.0), ("aq-T0b".to_owned(), 2000.25)]
    );
    assert_eq!(track_events::recent_real(&db, 176_400.0), Ok(2));
    assert_eq!(track_events::recent_real(&db, 200_000.0), Ok(0));
    assert!(track_events::last_real_stamps(&d.join("nope.db")).is_empty());
    assert_eq!(
        track_events::recent_real(&d.join("nope.db"), 1.0),
        Err("tasks.db missing".to_owned())
    );
}

/// Every expected value was printed by `track_events.py` at freeze
/// `2b2096bf06` on the same rows (#12294).
#[test]
fn track_events_task_progress_readers_match_python() {
    let d = tmp("events-progress");
    let db = d.join("tasks.db");
    let ins = |ts: &str, kind: &str, task: &str, src: &str, rf: &str, msg: &str| {
        format!(
            "INSERT OR IGNORE INTO events (ts, ingested, kind, real, task, ref, msg_id, src) VALUES ({ts}, 1.0, '{kind}', 1, {task}, '{rf}', '{msg}', '{src}');"
        )
    };
    let sql = [
        SCHEMA.to_owned(),
        ins("1000.5", "commit", "'aq-T0b@1120'", "stamp", "r", ""),
        ins("2000.25", "commit", "'aq-T0b@1121'", "stamp", "r", ""),
        ins("1500.0", "pr", "'aq-T1c'", "inferred", "r", ""),
        ins("90000.0", "ci", "'T93@1120'", "stamp", "r", ""),
        "INSERT INTO events (ts, ingested, kind, real, task, ref, src) VALUES (95000.0, 1.0, 'ci', 0, 'T93@1120', 'r', 'stamp');".to_owned(),
        ins("96000.0", "ci", "NULL", "stamp", "r", ""),
        ins("1500.0", "ledger", "'aq-T0b'", "ilio", "1500|ab12", ""),
        ins("1700.75", "owner", "'aq-T0b'", "owner", "D4k", ""),
        ins("1600.0", "pr", "'aq-T0b@1121'", "inferred", "#41", "MERGED"),
        ins("1800.0", "owner", "'aq-T0bx'", "owner", "D5k", ""),
    ]
    .join("\n");
    let ok = Command::new("sqlite3")
        .arg(&db)
        .arg(sql)
        .status()
        .expect("sqlite3")
        .success();
    assert!(ok, "fixture database");
    // The ledger and owner kinds are not src='stamp': the stamp readers do not move.
    let stamps: Vec<(String, f64)> = track_events::last_real_stamps(&db).into_iter().collect();
    assert_eq!(
        stamps,
        [("T93".to_owned(), 90_000.0), ("aq-T0b".to_owned(), 2000.25)]
    );
    assert_eq!(track_events::recent_real(&db, 176_400.0), Ok(2));
    assert_eq!(track_events::max_eid(&db), 10);
    assert_eq!(track_events::max_eid(&d.join("nope.db")), 0);
    let ev = |eid: i64, ts: f64, kind: &str, rf: &str, msg: &str| {
        (eid, ts, kind.to_owned(), rf.to_owned(), msg.to_owned())
    };
    let tasks = ["aq-T0b", "T93", "aq-T9z"].map(str::to_owned);
    let got = track_events::task_events(&db, &tasks);
    let want: BTreeMap<String, Vec<track_events::TaskEvent>> = BTreeMap::from([
        (
            "aq-T0b".to_owned(),
            vec![
                ev(1, 1000.5, "commit", "r", ""),
                ev(7, 1500.0, track_events::LEDGER, "1500|ab12", ""),
                ev(9, 1600.0, "pr", "#41", "MERGED"),
                ev(8, 1700.75, track_events::OWNER, "D4k", ""),
                ev(2, 2000.25, "commit", "r", ""),
            ],
        ),
        (
            "T93".to_owned(),
            vec![
                ev(4, 90_000.0, "ci", "r", ""),
                ev(5, 95_000.0, "ci", "r", ""),
            ],
        ),
        ("aq-T9z".to_owned(), vec![]),
    ]);
    assert_eq!(got, want);
    let none = track_events::task_events(&d.join("nope.db"), &tasks[..1]);
    assert_eq!(none, BTreeMap::from([("aq-T0b".to_owned(), vec![])]));
    let empty = d.join("empty.db");
    std::fs::write(&empty, b"").expect("empty db");
    assert_eq!(track_events::max_eid(&empty), 0);
    assert_eq!(
        track_events::task_events(&empty, &tasks[..1]),
        BTreeMap::from([("aq-T0b".to_owned(), vec![])])
    );
    assert_eq!(track_events::bare("aq-T0b@1121"), "aq-T0b");
    assert_eq!(track_events::bare(""), "");
}
