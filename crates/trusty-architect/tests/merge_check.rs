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
const GOOD: &str = "Closing.\n\n- AC1: pass, see #12\n- AC2: pass, run 991";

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

/// An archive line for a task of issue `n` that a person closed at `t`.
fn hand_line(n: u64, t: i64) -> String {
    let item = json!({"id": format!("zz-T9{n}"), "title": format!("verify {REPO}#{n}"),
        "status": "done"});
    let line = json!({"archived_at": at(t), "closed_at": at(t), "kind": "task", "cv": 0,
        "item": item});
    format!("{line}\n")
}

/// Issue 7's task, closed by a person at `T0 - DAY`.
fn hand_closed(w: &World, file: &str) {
    std::fs::write(w.il().join(file), hand_line(7, T0 - DAY)).unwrap();
}

#[test]
fn key_only_in_an_archive_is_not_added_again_and_is_named_once() {
    for file in ["archive.jsonl", "archive-202310.jsonl"] {
        let w = World::new("on");
        hand_closed(&w, file);
        w.merged(&[issue(7)]);
        w.run(T0, 0);
        let calls = w.calls().len();
        w.run(T0 + DAY, 0);
        assert_eq!(w.calls().len() - calls, 2, "it is not read alone each day");
        assert_eq!(w.tasks().len(), 0, "{file}");
        assert_eq!(w.alerts().len(), 1, "{file}");
        assert!(w.list().contains("closed by hand"), "{file}: {}", w.list());
    }
}

#[test]
fn an_issue_reopened_after_a_hand_closed_task_gets_a_live_task() {
    // Reopened before the task closed is not after it.
    let w = World::new("on");
    hand_closed(&w, "archive.jsonl");
    w.reopened(7, &[T0 - 2 * DAY]);
    w.merged(&[issue(7)]);
    w.run(T0, 0);
    assert_eq!(w.tasks().len(), 0);
    // Reopened since: also when it lost the label or is closed again already.
    let mut unlabelled = issue(7);
    unlabelled["labels"] = json!([]);
    for row in [unlabelled, closed(7, T0 + DAY)] {
        let w = World::new("on");
        hand_closed(&w, "archive.jsonl");
        w.reopened(7, &[T0 - 2 * DAY, T0]);
        w.changed(&[row]);
        w.run(T0 + DAY, 0);
        assert_eq!(w.tasks().len(), 1);
    }
}

#[test]
fn the_latest_closed_task_of_an_issue_decides() {
    let w = World::new("on");
    hand_closed(&w, "archive.jsonl");
    let older = hand_line(7, T0 - 3 * DAY);
    std::fs::write(w.il().join("archive-202310.jsonl"), older).unwrap();
    w.reopened(7, &[T0 - 2 * DAY]);
    w.merged(&[issue(7)]);
    w.run(T0, 0);
    assert_eq!(
        w.tasks().len(),
        0,
        "the last task closed after the reopening"
    );
}

#[test]
fn an_issue_named_as_closed_by_hand_is_named_again_when_it_is_reopened() {
    let w = World::new("on");
    hand_closed(&w, "archive.jsonl");
    w.merged(&[issue(7)]);
    w.run(T0, 0);
    assert_eq!((w.tasks().len(), w.alerts().len()), (0, 1));
    w.reopened(7, &[T0 + 600]);
    w.changed(&[issue(7)]);
    w.run(T0 + DAY, 0);
    assert_eq!((w.tasks().len(), w.alerts().len()), (1, 2));
    assert!(w.list().contains("new: no check yet"), "{}", w.list());
}

#[test]
fn many_reopened_issues_stay_inside_the_request_bound_and_none_is_lost() {
    let w = World::new("on");
    let lines: String = (1..=45).map(|n| hand_line(n, T0 - DAY)).collect();
    std::fs::write(w.il().join("archive.jsonl"), lines).unwrap();
    let rows: Vec<_> = (1..=45)
        .map(|n| {
            let mut row = issue(n);
            row["labels"] = json!([]);
            w.reopened(n, &[T0 - 600]);
            w.reply(&format!("issue-{n}"), &row.to_string(), false);
            row
        })
        .collect();
    w.changed(&rows);
    let mut calls = 0;
    for (d, want) in [(0, 38), (1, 45), (2, 45)] {
        w.run(T0 + d * DAY, 0);
        let now = w.calls().len();
        assert!(now - calls <= 42, "day {d}: {} requests", now - calls);
        calls = now;
        assert_eq!(w.tasks().len(), want, "day {d}");
        w.changed(&[]);
    }
}

/// Issue 7 closed with evidence and its task cleared at `T0 + DAY`.
fn cleared_world() -> World {
    let w = closed_world(None, &[comment(T0 + DAY, GOOD)]);
    w.run(T0 + DAY, 0);
    assert_eq!(w.tasks().len(), 0);
    w
}

#[test]
fn a_reopened_issue_has_one_live_task_again_and_goes_overdue() {
    let mut unlabelled = issue(7);
    unlabelled["labels"] = json!([]);
    for label in [true, false] {
        let w = cleared_world();
        if label {
            w.merged(&[issue(7)]);
        }
        w.changed(&[unlabelled.clone()]);
        w.run(T0 + 2 * DAY, 0);
        w.changed(&[]);
        w.run(T0 + 3 * DAY, 0);
        let tasks = w.tasks();
        assert_eq!(tasks.len(), 1, "one task and no duplicate");
        assert_eq!(tasks[0]["title"], format!("verify {KEY}"));
        let alerts = w.alerts().len();
        w.run(T0 + 9 * DAY, 0);
        assert_eq!(w.alerts().len(), alerts + 1);
        assert!(w.list().contains("overdue"), "{}", w.list());
    }
}

#[test]
fn a_reopened_issue_closed_again_clears_on_new_evidence_only() {
    // Closed, reopened and closed again within the hour before the second close.
    let (first, again) = (T0 + DAY, T0 + DAY + 1800);
    let old = comment(first, GOOD);
    for (new, left) in [
        (vec![], 1),
        (vec![comment(again, "closing again")], 1),
        (vec![comment(again, GOOD)], 0),
    ] {
        let w = cleared_world();
        w.reopened(7, &[first + 600]);
        w.changed(&[closed(7, again)]);
        w.reply("issue-7", &closed(7, again).to_string(), false);
        let mut rows = vec![old.clone()];
        rows.extend(new);
        w.comments(7, &rows);
        w.run(T0 + 2 * DAY, 0);
        w.changed(&[]);
        w.run(T0 + 3 * DAY, 0);
        assert_eq!(w.tasks().len(), left, "{rows:?}");
        let open = w.list().contains("closed without evidence");
        assert_eq!(open, left == 1, "{}", w.list());
    }
}

#[test]
fn an_issue_reopened_between_two_runs_clears_on_new_evidence_only() {
    // The task was live all the time; both closes fall between two runs.
    let w = closed_world(None, &[comment(T0 + DAY - 900, GOOD)]);
    w.reopened(7, &[T0 + DAY - 600]);
    w.run(T0 + DAY, 0);
    assert_eq!(w.tasks().len(), 1);
    // Over one page of events: the last reopening is not known.
    let w = closed_world(None, &[comment(T0 + DAY, GOOD)]);
    w.reply("events-7", "[]", true);
    w.run(T0 + DAY, 0);
    assert_eq!(w.tasks().len(), 1);
}

#[test]
fn a_cleared_issue_that_is_only_edited_stays_cleared() {
    let w = cleared_world();
    w.run(T0 + 2 * DAY, 0);
    assert_eq!((w.tasks().len(), w.alerts().len()), (0, 1));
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
    for want in [
        "labels=status:merged",
        "state=all",
        "/comments",
        "/events",
        "issues/8",
    ] {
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
        ("one of two", "- AC1: pass, #12"),
        ("no reference", "- AC1: pass\n- AC2: pass"),
        ("no verdict", "- AC1: see #12\n- AC2: run 991"),
        ("moved", "- AC1: pass, #12\n- AC2: moved to #14200"),
        ("a no", "- AC1: pass, #12\n- AC2: No, failed in run 991"),
        ("broken", "- AC1: pass, #12\n- AC2: still broken, see #12"),
        (
            "pass is not first",
            "- AC1: pass, #12\n- AC2: did not pass, #12",
        ),
        (
            "a longer word",
            "- AC1: pass, #12\n- AC2: passing soon, #12",
        ),
        (
            "on a condition",
            "- AC1: pass, #12\n- AC2: pass once #14200 lands",
        ),
        (
            "narrowed",
            "- AC1: pass, #12\n- AC2: pass on macOS, run 991",
        ),
        (
            "told in prose",
            "- AC1: pass, #12\n- AC2: pass. Moved to #14200",
        ),
        (
            "link text",
            "- AC1: pass, #12\n- AC2: pass, [still broken](https://x.example/1)",
        ),
        (
            "wrapped doubt",
            "- AC1: pass, #12\n- AC2: pass, run 991\n  but broken on Linux",
        ),
        (
            "prose after",
            "- AC1: pass, #12\n- AC2: pass, run 991\n\nStill broken on Linux.",
        ),
        (
            "prose between",
            "- AC1: pass, #12\n\nHm.\n\n- AC2: pass, run 991",
        ),
        (
            "two rows for one",
            "- AC1: pass, #12\n- AC2: moved to #13\n- AC2: pass, #12",
        ),
        ("range label", "- AC1-2: pass, #12"),
        ("two labels", "- AC1, AC2: pass, #12"),
        ("two in one row", "- AC1: pass, #12 AC2: pass, #12"),
        ("one row, no split", "- AC1 and AC2: pass, #12"),
        ("quoted reply", "> - AC1: pass, #12\n> - AC2: pass, run 991"),
        ("unticked", "- [ ] AC1: pass, #12\n- [ ] AC2: pass, run 991"),
        (
            "in a code fence",
            "```\nAC1: pass, #12\nAC2: pass, run 991\n```",
        ),
        ("plain list", "1. pass, #12\n2. pass, run 991"),
        ("a bare number", "- AC1: pass, #12\n- AC2: pass, 1000000"),
        ("a hex word", "- AC1: pass, #12\n- AC2: pass, defaced"),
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
    let broken = comment(T0 + DAY + 60, "Still broken, see #12.");
    for rows in [
        vec![outsider],
        vec![old],
        vec![comment(T0 + DAY, GOOD), later],
        vec![comment(T0 + DAY, GOOD), broken],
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
    let (a, b) = ("the first thing works well", "the second thing works well");
    let huge = format!("{BODY}{}", "x".repeat(70_000));
    let twice = format!("{BODY}\n\n{BODY}");
    let head = "## Acceptance criteria\n";
    // Every body states two criteria or more, or none that can be read.
    let bodies = [
        "No list here.".to_owned(),
        String::new(),
        huge,
        twice,
        format!("{head}- {a}\n\nOn Linux too:\n- {b}"),
        format!("{head}- {a}\n\n### On Linux\n- {b}"),
        format!("{head}- {a}\n\nOn Linux {b}."),
        format!("Acceptance criteria:\n- {a}\n\n## On Linux\n- {b}"),
        format!("{head}- {a}\n```text```\n- {b}"),
        format!("{head}- {a}\n```\nx\n```\n- {b}"),
        format!("{head}- {a}\n\n| {b} | x |"),
        format!("{head}- {a}\n\n> - {b}"),
        format!("{head}- {a}\n<li>{b}</li>"),
        format!("{head}- {a}\n\u{2022} {b}"),
        format!("{head}- {a}\nb) {b}"),
        format!("{head}- {a}\nAC2: {b}"),
        format!("{head}- {a}\n  - {b}"),
        format!("{head}  - {a}\n  - {b}\n- {b} again"),
        format!("{head}1. {a}\n3. {b}"),
        format!("{head}- {a}\n* {b}"),
        format!("{head}- AC2: {a}\n- AC1: {b}"),
        format!("{head}{b}\n- {a}"),
        format!("{head}- {a}\n<!-- - {b} -->"),
        format!("## Acceptance criteria: {b}\n- {a}"),
        format!("{head}- {a}\n\n## More acceptance criteria\n- {b}"),
        format!("{head}- {a}\n- {a}"),
    ];
    // One row per criterion, for a list read short and for the whole one.
    let one = "- AC1: pass, #12";
    let two = format!("{one}\n- AC2: pass, run 991");
    for body in bodies {
        for proof in [one, &two] {
            let w = closed_world(Some(&body), &[comment(T0 + DAY, proof)]);
            w.run(T0 + DAY, 0);
            assert_eq!(w.tasks().len(), 1, "{proof}\n---\n{body:.300}");
            assert!(w.list().contains("needs a person"), "{}", w.list());
        }
    }
}

#[test]
fn a_criterion_line_that_starts_with_an_issue_number_is_read_whole() {
    let body = "## Acceptance criteria\n- the first thing works as in\n#30 on Linux\n\
        - the second thing works well\n\n## Notes\n- a note";
    for (proof, left) in [("- AC1: pass, #13", 1), (GOOD, 0)] {
        let w = closed_world(Some(body), &[comment(T0 + DAY, proof)]);
        w.run(T0 + DAY, 0);
        assert_eq!(w.tasks().len(), left, "{proof}");
    }
}

#[test]
fn a_criterion_too_short_to_match_goes_to_a_person() {
    for short in ["PR", "It works", "pass", "tests pass now"] {
        let body = format!("## Acceptance criteria\n- {short}\n");
        for text in [
            format!("- {short}: pass, #12"),
            "- AC1: pass, #12".to_owned(),
        ] {
            let w = closed_world(Some(&body), &[comment(T0 + DAY, &text)]);
            w.run(T0 + DAY, 0);
            assert_eq!(w.tasks().len(), 1, "{short}: {text}");
            assert!(w.list().contains("needs a person"), "{}", w.list());
        }
    }
}

#[test]
fn one_row_cannot_prove_two_criteria() {
    let (a, b) = (
        "the first thing works well",
        "the first thing works well: pass",
    );
    let body = format!("## Acceptance criteria\n- {a}\n- {b}");
    for text in [
        format!("- {b}, #12"),
        format!("- {a}: pass, #12 {b}, #12"),
        format!("> {a}\n> {b}\n\nPass, #12"),
    ] {
        let w = closed_world(Some(&body), &[comment(T0 + DAY, &text)]);
        w.run(T0 + DAY, 0);
        assert_eq!(w.tasks().len(), 1, "{text}");
    }
}

#[test]
fn a_later_comment_with_unread_text_withdraws_earlier_passes() {
    let row = "- AC1: pass, #14";
    for (later, left) in [
        (
            "AC2, the Mac half, failed live in run 995.\n\n- AC1: pass, #14",
            1,
        ),
        ("The Mac check is still broken.\n\n- AC1: pass, #14", 1),
        ("```\nAC2 broke\n```\n- AC1: pass, #14", 1),
        ("> AC2 broke\n\n- AC1: pass, #14", 1),
        ("## AC2 broke\n- AC1: pass, #14", 1),
        // Rows alone, or prose with a row for every criterion, stand.
        (row, 0),
        ("- AC1: pass, #14\n\n\u{1f916} Generated with a tool", 0),
        ("Checked again.\n\n- AC1: pass, #14\n- AC2: pass, #15", 0),
    ] {
        let rows = [comment(T0 + DAY, GOOD), comment(T0 + DAY + 60, later)];
        let w = closed_world(None, &rows);
        w.run(T0 + DAY, 0);
        assert_eq!(w.tasks().len(), left, "{later}");
        if left == 1 {
            assert!(
                w.list().contains("criterion 2; needs a person"),
                "{}",
                w.list()
            );
        }
    }
}

#[test]
fn only_a_label_line_ends_the_criteria_list() {
    let list =
        "## Acceptance criteria\n- the first thing works well\n- the second thing works well";
    for (line, left) in [
        ("Follow-up runs must also work on Linux", 1),
        ("Related settings keep their value on Linux", 1),
        ("Refs to old names must also work", 1),
        ("Refs #12 must also work on Linux", 1),
        ("Part of the run must also work on Linux", 1),
        ("--- the third thing works well", 1),
        ("Related: #12 (its rebuild waits for this)", 0),
        ("Follow-up: #13", 0),
        ("Follow-ups: none", 0),
        ("Refs #12, #13.", 0),
        ("Part of #12.", 0),
        ("---", 0),
    ] {
        let w = closed_world(
            Some(&format!("{list}\n\n{line}")),
            &[comment(T0 + DAY, GOOD)],
        );
        w.run(T0 + DAY, 0);
        assert_eq!(w.tasks().len(), left, "{line}: {}", w.list());
        if left == 1 {
            assert!(w.list().contains("needs a person"), "{}", w.list());
        }
    }
}

#[test]
fn unread_pages_of_changed_issues_are_read_by_the_next_run() {
    let w = World::new("on");
    w.merged(&[issue(7)]);
    w.run(T0, 0);
    // Ten full pages and more to come: issue 7's close is on an unread page.
    let last = T0 + 5000;
    let page: Vec<_> = (0..100)
        .map(|i| {
            let mut row = issue(1000 + i);
            row["updated_at"] = json!(at(last - 99 + i as i64));
            row
        })
        .collect();
    for n in 1..=10 {
        w.reply(&format!("changed-{n}"), &json!(page).to_string(), true);
    }
    w.merged(&[]);
    // Issue 7 is in no page read, so its last mark stands.
    w.run(T0 + DAY, 0);
    assert_eq!(w.tasks().len(), 1);
    let before = w.calls().len();
    w.changed(&[closed(7, T0 + 6000)]);
    w.comments(7, &[]);
    w.run(T0 + 2 * DAY, 0);
    let calls = w.calls()[before..].join("\n");
    assert!(calls.contains(&format!("since={}&", at(last))), "{calls}");
    assert!(w.list().contains("closed without evidence"), "{}", w.list());
}

#[test]
fn over_100_closing_comments_go_to_a_person() {
    let w = closed_world(None, &[]);
    let mut rows = vec![comment(T0 + DAY, "note"); 99];
    rows.push(comment(T0 + DAY, GOOD));
    w.reply("comments-7", &json!(rows).to_string(), true);
    w.run(T0 + DAY, 0);
    assert_eq!(w.tasks().len(), 1);
    assert!(
        w.list().contains("over 100 closing comments"),
        "{}",
        w.list()
    );
    // Exactly one full page is read to its end.
    let w = closed_world(None, &rows);
    w.run(T0 + DAY, 0);
    assert_eq!(w.tasks().len(), 0);
}

#[test]
fn the_same_number_in_two_repositories_is_two_issues() {
    let w = World::new("on");
    std::fs::write(
        w.root().join("local/architect.json"),
        json!({"repos": {"a": {"slug": REPO}, "b": {"slug": "example-org/other"}}}).to_string(),
    )
    .unwrap();
    // The stub answers both alike: issue 7 is merged and open in each.
    w.merged(&[issue(7)]);
    w.run(T0, 0);
    let titles = |w: &World| {
        let mut t: Vec<String> = w.tasks().iter().map(|t| t["title"].to_string()).collect();
        t.sort();
        t
    };
    let both = [
        format!("\"verify {KEY}\""),
        "\"verify example-org/other#7\"".to_owned(),
    ];
    assert_eq!(titles(&w), both);
    // Closed without evidence in the first one only: the second one's read
    // does not take it off the list.
    w.merged(&[]);
    w.only("other", "changed-1", &json!([issue(7)]).to_string());
    w.changed(&[closed(7, T0 + 600)]);
    w.comments(7, &[]);
    w.run(T0 + DAY, 0);
    let listed = format!("{KEY}: closed without evidence");
    assert!(w.list().contains(&listed), "{}", w.list());
    // Closed with evidence in the first one only.
    w.merged(&[]);
    w.only("other", "changed-1", &json!([issue(7)]).to_string());
    w.changed(&[closed(7, T0 + 2 * DAY)]);
    w.comments(7, &[comment(T0 + 2 * DAY, GOOD)]);
    w.run(T0 + 2 * DAY, 0);
    assert_eq!(titles(&w), both[1..]);
    w.only("other", "changed-1", "[]");
    w.changed(&[]);
    w.run(T0 + 3 * DAY, 0);
    assert_eq!(titles(&w), both[1..], "the first one's task stays cleared");
}

/// `(body, closing comment)` of a real closed issue of this repository; one word of 13876 is changed.
fn real(n: u64) -> (String, String) {
    let dir = env!("CARGO_MANIFEST_DIR");
    let path = format!("{dir}/tests/fixtures/merge_check/{n}.json");
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let s = |k: &str| v[k].as_str().unwrap().to_owned();
    (s("body"), s("close"))
}

#[test]
fn real_closing_comments_without_a_plain_pass_row_wait_for_a_person() {
    // The criteria of all four are read whole; no comment has the rows.
    for (n, open) in [
        (13438, "criterion 1, 2, 3, 4, 5;"),
        (13387, "criterion 1, 2, 3, 4;"),
        (13768, "criterion 1, 2, 3, 4;"),
        (13876, "criterion 1, 2, 3;"),
    ] {
        let (body, close) = real(n);
        let w = closed_world(Some(&body), &[comment(T0 + DAY, &close)]);
        w.run(T0 + DAY, 0);
        assert_eq!(w.tasks().len(), 1, "{n}");
        assert!(w.list().contains(open), "{n}: {}", w.list());
    }
}

#[test]
fn the_shape_of_the_real_comments_clears_with_a_pass_and_a_reference_each() {
    for n in [13438, 13387, 13768, 13876] {
        let (body, close) = real(n);
        // The quoted criteria as the closer wrote them, each with a short answer.
        let quotes: Vec<&str> = close.lines().filter(|l| l.starts_with("> ")).collect();
        let answer = "Pass: [CI](https://example.com/runs/1), run 991.";
        let mut text = "**Verified, closing as completed.** Change: PR #1.\n".to_owned();
        for q in &quotes {
            text += &format!("\n{q}\n\n{answer}\n");
        }
        text += "\n\u{1f916} Generated with a tool";
        for (text, left) in [
            (text.clone(), 0),
            (text.replacen(answer, "Live: run 991.", 1), 1),
        ] {
            let w = closed_world(Some(&body), &[comment(T0 + DAY, &text)]);
            w.run(T0 + DAY, 0);
            assert_eq!(w.tasks().len(), left, "{n}: {}\n{text}", w.list());
        }
    }
}

#[test]
fn full_evidence_clears_the_task() {
    let whole = "- The planted issue is caught by the job: pass, PR 12\n\
        - [x] A second run adds **nothing** - **Pass** (commit 7180713a63, https://example.com/1)";
    let quoted = "Done.\n\n> The planted issue is caught by the job.\n\nPass. PR 12\n\n\
        > 2. A second run adds nothing.\n\nPassed: run 991";
    let table = "| Criterion | Verdict | Evidence |\n|---|---|---|\n\
        | AC1 | pass | #12 |\n| AC2 | pass | run 991 |";
    let last = "- AC1: no, #11\n- AC2: pass, run 991";
    for (rows, why) in [
        (vec![GOOD], "labels"),
        (vec![whole], "whole text"),
        (vec![quoted], "quoted criteria"),
        (vec![table], "table"),
        (vec![last, "- AC1: pass, #12"], "the latest row decides"),
    ] {
        let rows: Vec<_> = (0..)
            .zip(rows)
            .map(|(i, t)| comment(T0 + DAY + i, t))
            .collect();
        let w = closed_world(None, &rows);
        w.run(T0 + DAY, 0);
        assert_eq!(w.tasks().len(), 0, "{why}: {}", w.list());
        assert_eq!(w.alerts().len(), 1, "{why}");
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
    for file in ["merged-1", "changed-1", "comments-7", "events-7"] {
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
        w.reopened(n, &[]);
    }
    w.reply("merged-1", &json!(all[60..160]).to_string(), true);
    w.reply("merged-2", &json!(all[160..]).to_string(), false);
    w.changed(&rows);
    let (mut calls, mut left) = (w.calls().len(), Vec::new());
    for d in 1..=6 {
        w.run(T0 + d * DAY, 0);
        let now = w.calls().len();
        assert!(now - calls <= 43, "day {d}: {} requests", now - calls);
        calls = now;
        left.push(w.tasks().len());
        w.changed(&[]);
    }
    assert_eq!(left, [161, 148, 135, 122, 120, 120]);
    // An unchanged backlog costs the three list requests and no more.
    w.run(T0 + 7 * DAY, 0);
    assert_eq!(w.calls().len() - calls, 3);
}
