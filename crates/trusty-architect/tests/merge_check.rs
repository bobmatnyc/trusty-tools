//! #14154: the daily merge-to-check job, through its shipped verb and its own
//! GitHub client over a stub `gh`. Every file is under a temp root.

mod merge_check_support;
mod sched_support;

use merge_check_support::*;
use sched_support::{FakeRunner, engine, layout, tick_and_wait};
use serde_json::json;
use trusty_architect::FakeClock;
use trusty_architect::sched::Registry;

const KEY: &str = "example-org/example-repo#7";
const GOOD: &str = "Closing.\n\n- AC1: caught, see #12\n- AC2: second run clean, run 991";

/// Issue 7 planted and tracked at `T0`, then closed a day later with `comments`.
fn closed_world(body: Option<&str>, comments: &[serde_json::Value]) -> World {
    let w = World::new("on");
    w.merged(&[issue(7)]);
    w.run(T0, 0);
    assert_eq!(w.tasks().len(), 1);
    w.merged(&[]);
    let mut row = closed(7, T0 + DAY);
    if let Some(b) = body {
        row["body"] = json!(b);
    }
    w.changed(&[row]);
    w.comments(7, comments);
    w
}

// Done means 1.
#[test]
fn planted_merged_issue_gets_one_task_and_one_alert() {
    let w = World::new("on");
    w.merged(&[issue(7)]);
    w.run(T0, 0);
    let tasks = w.tasks();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["title"], format!("verify {KEY}"));
    assert_eq!(tasks[0]["to"], "pm-alpha");
    let alerts = w.alerts();
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert!(alerts[0]["detail"].as_str().unwrap().contains(KEY));
    assert!(w.list().contains(KEY));
}

#[test]
fn issue_without_a_usable_ws_label_goes_to_the_architect() {
    let w = World::new("on");
    let mut bad = issue(8);
    bad["labels"] = json!([{"name": "status:merged"}, {"name": "ws/$(rm -rf x)"}]);
    w.merged(&[bad]);
    w.run(T0, 0);
    assert_eq!(w.tasks()[0]["to"], "architect");
}

// Done means 2.
#[test]
fn second_run_adds_no_task_and_no_alert() {
    let w = World::new("on");
    w.merged(&[issue(7)]);
    w.run(T0, 0);
    w.run(T0 + 3600, 0);
    w.run(T0 + DAY, 0);
    assert_eq!((w.tasks().len(), w.alerts().len()), (1, 1));
}

#[test]
fn a_new_issue_after_todays_alert_is_named_the_next_day() {
    let w = World::new("on");
    w.merged(&[issue(7)]);
    w.run(T0, 0);
    w.merged(&[issue(7), issue(9)]);
    w.run(T0 + 3600, 0);
    assert_eq!((w.tasks().len(), w.alerts().len()), (2, 1));
    w.run(T0 + DAY, 0);
    let alerts = w.alerts();
    assert_eq!(alerts.len(), 2);
    let detail = alerts[1]["detail"].as_str().unwrap();
    assert!(detail.contains("#9") && !detail.contains("#7"), "{detail}");
}

#[test]
fn reopened_issue_reuses_its_key() {
    let w = closed_world(None, &[comment(T0 + DAY, "done")]);
    w.run(T0 + DAY, 0);
    w.merged(&[issue(7)]);
    w.changed(&[]);
    w.run(T0 + 2 * DAY, 0);
    assert_eq!(w.tasks().len(), 1);
    assert_eq!(
        w.alerts().len(),
        2,
        "the reopened issue is no longer listed"
    );
}

#[test]
fn key_only_in_an_archive_is_not_added_again_and_is_named_once() {
    for file in ["archive.jsonl", "archive-202310.jsonl"] {
        let w = World::new("on");
        let line = json!({"archived_at": "2023-10-01T00:00Z", "kind": "task", "cv": 0,
            "item": {"id": "zz-T01", "title": format!("verify {KEY}"), "status": "done"}});
        std::fs::write(w.il().join(file), format!("{line}\n")).unwrap();
        w.merged(&[issue(7)]);
        w.run(T0, 0);
        w.run(T0 + DAY, 0);
        assert_eq!(w.tasks().len(), 0, "{file}");
        assert_eq!(w.alerts().len(), 1, "{file}");
        assert!(w.list().contains("reopened"), "{file}: {}", w.list());
    }
}

// Done means 3.
#[test]
fn the_job_makes_no_github_write() {
    let w = closed_world(None, &[comment(T0 + DAY, GOOD)]);
    w.merged(&[issue(8)]);
    w.run(T0 + DAY, 0);
    std::fs::remove_file(w.root().join("local/meta/merge-check.json")).unwrap();
    w.reply("issue-8", &issue(8).to_string(), false);
    w.merged(&[]);
    w.run(T0 + 2 * DAY, 0);
    let calls = w.calls();
    for want in ["labels=status:merged", "state=all", "/comments", "issues/8"] {
        assert!(calls.iter().any(|c| c.contains(want)), "{want}: {calls:?}");
    }
    for c in &calls {
        let words: Vec<&str> = c.split(' ').collect();
        assert_eq!(words.len(), 5, "one path and no field or input flag: {c}");
        assert_eq!(words[..4], ["api", "--method", "GET", "-i"], "{c}");
        assert!(
            words[4].starts_with("repos/example-org/example-repo/issues"),
            "{c}"
        );
    }
}

// Done means 4.
#[test]
fn closed_without_evidence_for_each_criterion_keeps_its_task() {
    let cases = [
        ("no comment row", "All good, merged as #12."),
        ("one of two", "- AC1: see #12"),
        ("no reference", "- AC1: works\n- AC2: works"),
        ("failed check", "- AC1: see #12\n- AC2: failed in run 991"),
        ("narrowed", "- AC1: see #12\n- AC2: only on macOS, run 991"),
        ("range label", "- AC1-2: see #12"),
        ("quoted reply", "> - AC1: see #12\n> - AC2: run 991"),
        ("unticked", "- [ ] AC1: see #12\n- [ ] AC2: run 991"),
        ("in a code fence", "```\nAC1: see #12\nAC2: run 991\n```"),
        ("plain list", "1. merged #12\n2. released in run 991"),
    ];
    for (why, text) in cases {
        let w = closed_world(None, &[comment(T0 + DAY, text)]);
        w.run(T0 + DAY, 0);
        assert_eq!(w.tasks().len(), 1, "{why}");
        assert_eq!(w.alerts().len(), 2, "{why}");
        assert!(
            w.list().contains("closed without evidence"),
            "{why}: {}",
            w.list()
        );
        // It stays listed on a day when the issue did not change.
        w.changed(&[]);
        w.run(T0 + 2 * DAY, 0);
        assert_eq!((w.tasks().len(), w.alerts().len()), (1, 3), "{why}");
    }
}

#[test]
fn evidence_from_an_outsider_an_old_comment_or_a_later_failure_does_not_count() {
    let mut outsider = comment(T0 + DAY, GOOD);
    outsider["author_association"] = json!("NONE");
    let old = comment(T0, GOOD);
    let later = comment(T0 + DAY + 60, "The live check failed on the Mac.");
    for rows in [
        vec![outsider],
        vec![old],
        vec![comment(T0 + DAY, GOOD), later],
    ] {
        let w = closed_world(None, &rows);
        w.run(T0 + DAY, 0);
        assert_eq!(w.tasks().len(), 1, "{rows:?}");
    }
}

#[test]
fn not_planned_close_keeps_its_task() {
    let w = closed_world(None, &[comment(T0 + DAY, GOOD)]);
    let mut row = closed(7, T0 + DAY);
    row["state_reason"] = json!("not_planned");
    w.changed(&[row]);
    w.run(T0 + DAY, 0);
    assert_eq!(w.tasks().len(), 1);
}

#[test]
fn unreadable_criteria_keep_the_task_and_mark_it_for_a_person() {
    let huge = format!("{BODY}{}", "x".repeat(70_000));
    let twice = format!("{BODY}\n\n{BODY}");
    let split = "## Acceptance criteria\n- a thing works\n\nOn Linux too:\n- b thing works";
    for body in ["No list here.", "", &huge, &twice, split] {
        let w = closed_world(Some(body), &[comment(T0 + DAY, GOOD)]);
        w.run(T0 + DAY, 0);
        assert_eq!(w.tasks().len(), 1);
        assert!(w.list().contains("needs a person"), "{}", w.list());
    }
}

#[test]
fn full_evidence_clears_the_task() {
    let quoted = "Acceptance criteria:\n- The planted issue is caught by the job: PR 12\n\
        - A second run adds **nothing**: 9 passed; 0 failed, https://example.com/run/1";
    let numbered = "## Acceptance criteria\n1. caught in #12\n2. clean in run 991";
    let table = "| AC1 | see #12 |\n| AC2 | run 991 |";
    for text in [GOOD, quoted, numbered, table] {
        let w = closed_world(None, &[comment(T0 + DAY, text)]);
        w.run(T0 + DAY, 0);
        assert_eq!(w.tasks().len(), 0, "{text}");
        assert_eq!(w.alerts().len(), 1, "{text}");
        let archive = std::fs::read_to_string(w.il().join("archive.jsonl")).unwrap();
        assert!(archive.contains(&format!("verify {KEY}")));
    }
}

// Done means 5.
#[test]
fn switch_off_does_nothing() {
    for mode in ["", "off"] {
        let w = World::new(mode);
        w.merged(&[issue(7)]);
        let before = w.files();
        w.run(T0, 0);
        assert_eq!(w.files(), before);
        assert!(w.calls().is_empty());
        let text = std::fs::read_to_string(w.root().join("local/meta/registry.json")).unwrap();
        let reg = Registry::parse(&text, &w.root().join("local/meta/registry.json")).unwrap();
        assert_eq!(reg.jobs.len(), 1, "no builtin job when off");
    }
}

#[test]
fn switch_on_runs_the_builtin_job_once_a_day() {
    let w = World::new("on");
    let path = w.root().join("local/meta/registry.json");
    let reg = Registry::parse(&std::fs::read_to_string(&path).unwrap(), &path).unwrap();
    let (clock, runner) = (FakeClock::new(T0 as f64), FakeRunner::new());
    let mut e = engine(&w.root(), &clock, &runner, reg);
    let mut starts = 0;
    for _ in 0..48 {
        let (started, _) = tick_and_wait(&mut e);
        starts += started.iter().filter(|s| *s == "merge-check").count();
        sched_support::advance(&clock, 3600);
    }
    assert_eq!(starts, 2);
    let calls = runner.calls.lock().unwrap();
    let spec = calls.iter().find(|c| c.argv[0] != "x").unwrap();
    assert_eq!(spec.argv[1], "merge-check");
    assert_eq!(spec.cwd, layout(&w.root()).root);
}

#[test]
fn an_unknown_mode_or_repository_is_refused() {
    for mc in [
        json!({"mode": "yes"}),
        json!({"mode": "on", "repos": ["a/../b"]}),
    ] {
        let text = json!({"version": 1, "merge_check": mc, "jobs": [{"id": "job1", "title": "t",
            "owner": "architect", "kind": "script", "script": {"argv": ["x"]},
            "schedule": {"every": "1d"}, "enabled": true}]});
        assert!(Registry::parse(&text.to_string(), std::path::Path::new("r.json")).is_err());
    }
}

#[test]
fn report_mode_shows_the_run_and_writes_nothing() {
    let w = World::new("report");
    w.merged(&[issue(7), issue(9)]);
    let before = w.files();
    let out = w.run(T0, 0);
    assert_eq!(w.files(), before);
    assert!(out.contains("would add 2 task(s)"), "{out}");
    assert!(out.contains(KEY) && out.contains("would alert"), "{out}");
}

#[test]
fn a_task_stays_open_when_the_label_is_gone() {
    let w = World::new("on");
    w.merged(&[issue(7)]);
    w.run(T0, 0);
    let mut row = issue(7);
    row["labels"] = json!([]);
    w.merged(&[]);
    w.changed(&[row]);
    w.run(T0 + DAY, 0);
    w.changed(&[]);
    w.run(T0 + 7 * DAY, 0);
    assert_eq!((w.tasks().len(), w.alerts().len()), (1, 2));
}

#[test]
fn overdue_is_seven_days_or_thirty_with_a_named_blocker() {
    for (note, first) in [("", 7), ("blocked by #99", 30), ("blocker: none", 7)] {
        let w = World::new("on");
        w.merged(&[issue(7)]);
        w.run(T0, 0);
        w.edit_state(|st| st["tasks"][0]["pulse"] = json!(note));
        w.run(T0 + (first - 1) * DAY, 0);
        assert_eq!(w.alerts().len(), 1, "{note}");
        w.run(T0 + first * DAY, 0);
        w.run(T0 + first * DAY + 60, 0);
        assert_eq!(w.alerts().len(), 2, "{note}");
        assert!(w.list().contains("overdue"));
    }
}

/// After a failed run: the task is still there, nothing was added, one failure
/// alert names the reason, and the exit code is 1.
fn assert_failed(w: &World, now: i64, why: &str) {
    let before = w.tasks();
    let alerts = w.alerts().len();
    let out = w.run(now, 1);
    assert_eq!(w.tasks(), before, "{why}");
    let rows = w.alerts();
    assert_eq!(rows.len(), alerts + 1, "{why}: {out}");
    let detail = rows[alerts]["detail"].as_str().unwrap();
    assert!(
        detail.contains("failed") && detail.contains(why),
        "{detail}"
    );
}

#[test]
fn github_read_errors_change_nothing_and_alert() {
    for file in ["merged-1", "changed-1", "comments-7"] {
        let w = closed_world(None, &[comment(T0 + DAY, GOOD)]);
        w.merged(&[issue(9)]);
        w.fail(file, "gh: Server Error (HTTP 502)");
        assert_failed(&w, T0 + DAY, "HTTP 502");
        w.heal(file);
        w.run(T0 + DAY + 60, 0);
        let left = w.tasks();
        assert_eq!(left.len(), 1, "the retry closes 7 and adds 9");
        assert_eq!(left[0]["title"], "verify example-org/example-repo#9");
    }
}

#[test]
fn a_partial_page_changes_nothing_and_alerts() {
    let good = issue(9).to_string();
    for (body, next) in [
        (format!("[{good},"), false),
        (String::new(), false),
        (r#"{"message":"x"}"#.to_owned(), false),
        (format!("[{good},{{\"state\":\"open\"}}]"), false),
        (format!("[{good}]"), true),
    ] {
        let w = World::new("on");
        w.reply("merged-1", &body, next);
        assert_failed(&w, T0, "partial");
    }
    // A second page that cannot be read discards the first.
    let w = World::new("on");
    let page: Vec<_> = (1..=100).map(issue).collect();
    w.reply("merged-1", &json!(page).to_string(), true);
    w.fail("merged-2", "gh: Bad Gateway (HTTP 502)");
    assert_failed(&w, T0, "HTTP 502");
}

#[test]
fn a_rate_limit_stops_the_run_and_alerts() {
    let w = World::new("on");
    w.fail(
        "merged-1",
        "gh: API rate limit exceeded for user (HTTP 403)",
    );
    assert_failed(&w, T0, "rate limit");
    assert_eq!(w.calls().len(), 1);
    let w = World::new("on");
    let stamp = json!({"until": T0 + 600}).to_string();
    std::fs::write(w.root().join("inbox/gh-cooldown.json"), stamp).unwrap();
    assert_failed(&w, T0, "cooldown");
    assert!(w.calls().is_empty());
}

#[test]
fn an_unreadable_ledger_changes_nothing_and_alerts() {
    for (file, text) in [
        ("state.json", "{\"v\":"),
        ("parked.json", "{"),
        (
            "archive.jsonl",
            "{\"item\":{\"title\":\"verify example-org/exa",
        ),
        ("merge-check.json", "{"),
    ] {
        let w = World::new("on");
        w.merged(&[issue(7)]);
        let dir = if file == "merge-check.json" {
            w.root().join("local/meta")
        } else {
            w.il()
        };
        std::fs::write(dir.join(file), text).unwrap();
        w.run(T0, 1);
        assert_eq!(std::fs::read_to_string(dir.join(file)).unwrap(), text);
        assert_eq!(w.alerts().len(), 1, "{file}");
        assert!(w.alerts()[0]["detail"].as_str().unwrap().contains("failed"));
    }
}

#[test]
fn a_missing_ledger_is_a_failure_and_not_an_empty_one() {
    let w = World::new("on");
    w.merged(&[issue(7)]);
    std::fs::remove_file(w.il().join("state.json")).unwrap();
    assert_failed(&w, T0, "state.json missing");
}

#[test]
fn a_second_run_at_the_same_time_changes_nothing_and_alerts() {
    let w = World::new("on");
    w.merged(&[issue(7)]);
    let lock = w.root().join("local/meta/merge-check.lock");
    let held = trusty_architect::poller::PollLock::acquire(&lock).unwrap();
    assert_failed(&w, T0, "held by another");
    assert!(w.calls().is_empty());
    drop(held);
}

#[test]
fn a_failed_ledger_write_alerts_and_is_retried() {
    let w = World::new("on");
    w.merged(&[issue(7)]);
    // A ledger at its size bar refuses every growing write.
    w.edit_state(|st| st["pad"] = json!("x".repeat(65_300)));
    assert_failed(&w, T0, "ledger");
    w.edit_state(|st| st["pad"] = json!(""));
    w.run(T0 + 60, 0);
    assert_eq!((w.tasks().len(), w.alerts().len()), (1, 2));
}

#[test]
fn a_failed_alert_write_is_an_error_and_the_issue_is_named_later() {
    let w = World::new("on");
    w.merged(&[issue(7)]);
    std::fs::create_dir(w.root().join("inbox/alerts.jsonl")).unwrap();
    w.run(T0, 1);
    std::fs::remove_dir(w.root().join("inbox/alerts.jsonl")).unwrap();
    w.run(T0 + 60, 0);
    assert_eq!((w.tasks().len(), w.alerts().len()), (1, 1));
}

#[test]
fn new_tasks_never_park_the_architects_own_work() {
    let w = World::new("on");
    w.edit_state(|st| {
        st["goals"] = json!([{"id": "zz-G01", "rank": 8, "title": "g", "finish": "",
            "status": "active", "maps": ""}]);
        let own = |i: u32| {
            json!({"id": format!("zz-T0{i}"), "goal": "zz-G01", "title": "own work",
            "status": "running", "to": "", "outcome": "", "created": "2023-10-01T00:00Z"})
        };
        st["tasks"] = (1..=8).map(own).collect();
    });
    w.merged(&[issue(7), issue(9)]);
    w.run(T0, 0);
    let state = std::fs::read_to_string(w.il().join("state.json")).unwrap();
    assert_eq!(state.matches("\"running\"").count(), 8, "{state}");
    assert_eq!(w.tasks().len(), 2);
}

#[test]
fn a_backfill_of_180_issues_stays_inside_the_request_bound() {
    let w = World::new("on");
    let all: Vec<_> = (1..=180).map(issue).collect();
    w.reply("merged-1", &json!(all[..100]).to_string(), true);
    w.reply("merged-2", &json!(all[100..]).to_string(), false);
    w.run(T0, 0);
    assert_eq!((w.tasks().len(), w.alerts().len()), (180, 1));
    assert_eq!(w.calls().len(), 3);
    assert!(w.list().contains("#180"));
    // 60 close in one day: at most 40 checks a run, and none is lost.
    let rows: Vec<_> = (1..=60).map(|n| closed(n, T0 + DAY)).collect();
    for (n, row) in (1..=60).zip(&rows) {
        w.reply(&format!("issue-{n}"), &row.to_string(), false);
        w.comments(n, &[comment(T0 + DAY, GOOD)]);
    }
    w.reply("merged-1", &json!(all[60..160]).to_string(), true);
    w.reply("merged-2", &json!(all[160..]).to_string(), false);
    w.changed(&rows);
    let (mut calls, mut left) = (w.calls().len(), Vec::new());
    for d in 1..=4 {
        w.run(T0 + d * DAY, 0);
        let now = w.calls().len();
        assert!(now - calls <= 43, "day {d}: {} requests", now - calls);
        calls = now;
        left.push(w.tasks().len());
        w.changed(&[]);
    }
    assert_eq!(left, [141, 121, 120, 120]);
    // An unchanged backlog costs the three list requests and no more.
    w.run(T0 + 5 * DAY, 0);
    assert_eq!(w.calls().len() - calls, 3);
}
