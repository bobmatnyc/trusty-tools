//! `ta plan` against the built binary (#12835).
//!
//! Why: the console (#12865) runs `ta plan` as a subprocess and reads its
//! exit status and its one JSON object; only the real binary shows both.
//! Every run is under a temporary `$HOME` holding two instance homes.
//! Test: this file IS the test.

mod common;

use std::path::PathBuf;
use std::process::Output;

use serde_json::Value;
use tempfile::TempDir;

/// A home whose `trusty-agents` holds `demo-a` and `demo-b`.
fn home() -> TempDir {
    let home = tempfile::tempdir().expect("home");
    for id in ["demo-a", "demo-b"] {
        let dir = home.path().join("trusty-agents").join(id);
        std::fs::create_dir_all(&dir).expect("instance");
        std::fs::write(dir.join("instructions.md"), "You help.\n").expect("md");
    }
    home
}

fn store_of(home: &TempDir, id: &str) -> PathBuf {
    home.path()
        .join("trusty-agents")
        .join(id)
        .join("stores")
        .join("plans.jsonl")
}

fn ta(home: &TempDir, args: &[&str]) -> Output {
    let mut words = vec!["plan"];
    words.extend_from_slice(args);
    common::ta(home).args(&words).output().expect("run ta")
}

/// The one JSON object a `--json` run printed; exit 0 required.
fn json(out: &Output) -> Value {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr: {stderr}");
    assert_eq!(stdout.lines().count(), 1, "one line: {stdout}");
    let value: Value = serde_json::from_str(&stdout).expect("json");
    assert!(value.is_object(), "{value}");
    value
}

const RULES: &[&[&str]] = &[
    &["--once", "2031-01-15T09:30"],
    &["--every", "15m"],
    &["--hourly"],
    &["--daily", "09:00"],
    &["--weekly", "monday", "08:15"],
    &["--monthly", "31", "07:00"],
];

#[test]
fn add_list_pause_resume_delete_print_one_json_object_each() {
    let home = home();
    let mut ids = Vec::new();
    for rule in RULES {
        let mut args = vec![
            "add",
            "--assistant",
            "demo-a",
            "--instruction",
            "Summarise the inbox\nthen file it",
            "--tz",
            "America/New_York",
            "--json",
        ];
        args.extend_from_slice(rule);
        let plan = json(&ta(&home, &args));
        assert_eq!(plan["assistant"], "demo-a");
        assert_eq!(plan["title"], "Summarise the inbox", "title is line one");
        assert_eq!(plan["tz"], "America/New_York");
        assert_eq!(plan["state"], "active");
        assert!(
            plan["next_run"].as_str().is_some_and(|t| t.ends_with('Z')),
            "{plan}"
        );
        assert!(plan["next_run_local"].as_str().is_some(), "{plan}");
        assert!(plan["cadence"].as_str().is_some(), "{plan}");
        ids.push(plan["id"].as_str().expect("id").to_string());
    }
    let text = std::fs::read_to_string(store_of(&home, "demo-a")).expect("store");
    assert_eq!(text.lines().count(), RULES.len());

    let listed = json(&ta(&home, &["list", "--json"]));
    assert_eq!(
        listed["plans"].as_array().expect("plans").len(),
        RULES.len()
    );
    let out = ta(&home, &["list", "--assistant", "demo-a"]);
    let lines = String::from_utf8_lossy(&out.stdout);
    assert!(lines.contains("monthly on day 31 at 07:00"), "{lines}");
    assert!(lines.contains("America/New_York"), "{lines}");
    let none = json(&ta(&home, &["list", "--assistant", "demo-b", "--json"]));
    assert_eq!(none, serde_json::json!({ "plans": [] }));

    let id = ids[3].as_str();
    let paused = json(&ta(&home, &["pause", id, "--json"]));
    assert_eq!(paused["state"], "paused");
    assert_eq!(paused["next_run"], Value::Null);
    let resumed = json(&ta(&home, &["resume", id, "--json"]));
    assert_eq!(resumed["state"], "active");
    assert!(resumed["next_run"].is_string());
    let deleted = json(&ta(&home, &["delete", id, "--json"]));
    assert_eq!(deleted["state"], "deleted");
    assert_eq!(deleted["id"], id);
    let listed = json(&ta(&home, &["list", "--json"]));
    let left = listed["plans"].as_array().expect("plans");
    assert_eq!(left.len(), RULES.len() - 1);
    assert!(left.iter().all(|p| p["id"] != id));
}

/// #14119: resuming a `--once` plan long after its time says it was missed.
#[test]
fn resuming_a_long_overdue_once_plan_reports_it_missed() {
    let line = |kind: &str, id: &str, rest: &str| {
        format!(r#"{{"kind":"{kind}","v":1,"id":"{id}","at":"2020-01-01T00:00:00Z"{rest}}}"#)
    };
    let created = r#","assistant":"demo-a","title":"t","instruction":"i","rule":{"kind":"once","at":"2020-01-02T09:00"},"tz":"UTC","next_run":"2020-01-02T09:00:00Z""#;
    let home = home();
    let store = store_of(&home, "demo-a");
    std::fs::create_dir_all(store.parent().expect("stores")).expect("stores");
    let mut text = String::new();
    for id in ["aaaaaaaaaaaa", "bbbbbbbbbbbb"] {
        text += &format!(
            "{}\n{}\n",
            line("created", id, created),
            line("paused", id, "")
        );
    }
    // Only the first record of a late resume reached the disk.
    let id = "cccccccccccc";
    let half = r#","next_run":"2020-01-02T09:00:00Z""#;
    text += &format!(
        "{}\n{}\n{}\n",
        line("created", id, created),
        line("paused", id, ""),
        line("resumed", id, half).replace("2020-01-01T00", "2020-02-01T00")
    );
    std::fs::write(&store, text).expect("seed");
    let again = json(&ta(&home, &["resume", id, "--json"]));
    assert_eq!(again["state"], "missed", "{again}");

    let missed = json(&ta(&home, &["resume", "aaaaaaaaaaaa", "--json"]));
    assert_eq!(missed["state"], "missed", "{missed}");
    assert_eq!(missed["next_run"], Value::Null);
    assert_eq!(missed["misses"], 1);

    let out = ta(&home, &["resume", "bbbbbbbbbbbb"]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{said}");
    assert!(said.starts_with("not resumed"), "{said}");
    assert!(said.contains("recorded as missed"), "{said}");
}

#[test]
fn an_invalid_rule_exits_2_with_a_message() {
    let home = home();
    let base = [
        "add",
        "--assistant",
        "demo-a",
        "--instruction",
        "x",
        "--json",
    ];
    let cases: &[&[&str]] = &[
        &["--monthly", "0", "09:00", "--tz", "UTC"],
        &["--monthly", "32", "09:00", "--tz", "UTC"],
        &["--every", "0m", "--tz", "UTC"],
        &["--daily", "25:00", "--tz", "UTC"],
        &["--weekly", "funday", "09:00", "--tz", "UTC"],
        &["--once", "2020-01-01T09:00", "--tz", "UTC"],
        &["--daily", "09:00", "--tz", "Mars/Base"],
        &["--daily", "09:00", "--hourly", "--tz", "UTC"],
        &["--tz", "UTC"],
        &["--daily", "09:00", "--tz", "UTC", "--bogus"],
    ];
    for extra in cases {
        let mut args = base.to_vec();
        args.extend_from_slice(extra);
        let out = ta(&home, &args);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{extra:?}: {stderr}");
        assert!(out.stdout.is_empty(), "{extra:?}");
        assert!(
            stderr.trim().len() > 10,
            "{extra:?} needs a message: {stderr}"
        );
    }
    for args in [
        &[
            "add",
            "--assistant",
            "nosuch",
            "--instruction",
            "x",
            "--hourly",
            "--tz",
            "UTC",
        ][..],
        &["pause", "000000000000", "--json"],
        &["frobnicate"],
    ] {
        let out = ta(&home, args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
    }
    assert!(
        !store_of(&home, "demo-a").exists(),
        "a refused add writes nothing"
    );
}

#[test]
fn a_schedule_without_a_zone_is_refused() {
    let home = home();
    let add = [
        "add",
        "--assistant",
        "demo-a",
        "--instruction",
        "x",
        "--daily",
        "09:00",
        "--json",
    ];
    let out = ta(&home, &add);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("no time zone"), "{stderr}");

    let profile = home.path().join(".trusty-agents").join("user.toml");
    std::fs::create_dir_all(profile.parent().expect("dir")).expect("dir");
    std::fs::write(&profile, "name = \"Test\"\ntimezone = \"Europe/Paris\"\n").expect("profile");
    let plan = json(&ta(&home, &add));
    assert_eq!(plan["tz"], "Europe/Paris");
}

#[test]
fn concurrent_processes_lose_no_record() {
    let home = home();
    let children: Vec<_> = (0..12)
        .map(|i| {
            let title = format!("p{i}");
            common::ta(&home)
                .args([
                    "plan",
                    "add",
                    "--assistant",
                    "demo-a",
                    "--instruction",
                    &title,
                ])
                .args(["--hourly", "--tz", "UTC", "--json"])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("spawn")
        })
        .collect();
    for child in children {
        let out = child.wait_with_output().expect("wait");
        json(&out);
    }
    let listed = json(&ta(&home, &["list", "--json"]));
    assert_eq!(listed["plans"].as_array().expect("plans").len(), 12);
    let text = std::fs::read_to_string(store_of(&home, "demo-a")).expect("store");
    assert_eq!(text.lines().count(), 12);
}

/// #12837: `--monitor` is shown in the view and refused on a `--once`.
#[test]
fn a_monitor_plan_is_marked_and_refused_on_once() {
    let home = home();
    let base = [
        "add",
        "--assistant",
        "demo-a",
        "--instruction",
        "x",
        "--json",
    ];
    let mut args = base.to_vec();
    args.extend_from_slice(&["--every", "15m", "--monitor", "--tz", "UTC"]);
    let plan = json(&ta(&home, &args));
    assert_eq!(plan["monitor"], true);
    assert_eq!(plan["misses"], 0);
    assert_eq!(plan["cadence"], "every 15m (monitor)");
    let mut once = base.to_vec();
    once.extend_from_slice(&["--once", "2031-01-15T09:30", "--monitor", "--tz", "UTC"]);
    let out = ta(&home, &once);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--monitor"));
}

// See #13112: `--origin-thread` is stored, listed, and a bad id exits 2.
#[test]
fn an_origin_thread_is_listed_and_a_bad_one_exits_2() {
    let home = home();
    let base = ["add", "--assistant", "demo-a", "--instruction", "x"];
    let mut args = base.to_vec();
    args.extend_from_slice(&["--hourly", "--tz", "UTC", "--json"]);
    args.extend_from_slice(&["--origin-thread", "thr_0123456789abcdef"]);
    let plan = json(&ta(&home, &args));
    assert_eq!(plan["origin_thread"], "thr_0123456789abcdef");
    let mut plain = base.to_vec();
    plain.extend_from_slice(&["--daily", "09:00", "--tz", "UTC", "--json"]);
    let plain = json(&ta(&home, &plain));
    assert!(plain.get("origin_thread").is_none(), "{plain}");
    let listed = json(&ta(&home, &["list", "--json"]));
    let linked: Vec<&Value> = listed["plans"]
        .as_array()
        .expect("plans")
        .iter()
        .filter(|p| p["origin_thread"] == "thr_0123456789abcdef")
        .collect();
    assert_eq!(linked.len(), 1, "{listed}");
    assert_eq!(linked[0]["id"], plan["id"]);
    let mut bad = base.to_vec();
    bad.extend_from_slice(&["--hourly", "--tz", "UTC", "--origin-thread", "thr/../x"]);
    let out = ta(&home, &bad);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--origin-thread"));
    let listed = json(&ta(&home, &["list", "--json"]));
    assert_eq!(listed["plans"].as_array().map(Vec::len), Some(2));
}

#[test]
fn plan_help_exits_zero() {
    let home = home();
    for args in [&["--help"][..], &["add", "--help"], &[]] {
        let out = ta(&home, args);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        assert!(stdout.contains("--monthly <day> HH:MM"), "{stdout}");
    }
}

/// #12800: a check is added with no rule, edited in place and listed with its
/// state; a source or an account the assistant cannot read exits 2.
#[test]
fn a_check_is_added_edited_and_listed() {
    let home = home();
    let config = home.path().join("trusty-agents/demo-a/config.toml");
    let table = "id = \"demo-a\"\n\n[gworkspace]\naccount = \"work\"\n";
    std::fs::write(config, table).expect("config");
    let add = |assistant: &str, check: &[&str]| {
        let mut args = vec!["add", "--assistant", assistant, "--tz", "UTC", "--json"];
        args.extend_from_slice(&["--instruction", "Tell me what needs me"]);
        args.extend_from_slice(check);
        ta(&home, &args)
    };
    for (assistant, check, why) in [
        (
            "demo-a",
            &["--check", "sms", "--account", "work"][..],
            "not available",
        ),
        ("demo-a", &["--check", "slack"], "may not check Slack"),
        (
            "demo-a",
            &["--check", "email", "--account", "other"],
            "main mail account",
        ),
        (
            "demo-b",
            &["--check", "email", "--account", "work"],
            "is not one of",
        ),
        ("demo-a", &["--check", "email"], "--account"),
        (
            "demo-a",
            &["--check", "email", "--account", "work", "--monitor"],
            "takes no --monitor",
        ),
    ] {
        let out = add(assistant, check);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{check:?}: {stderr}");
        assert!(stderr.contains(why), "{check:?}: {stderr}");
    }
    assert!(!store_of(&home, "demo-a").exists(), "nothing was saved");

    let plan = json(&add("demo-a", &["--check", "email", "--account", "work"]));
    let id = plan["id"].as_str().expect("id").to_string();
    assert_eq!(plan["cadence"], "every 15m");
    assert_eq!(plan["check"]["selection"], serde_json::json!(["INBOX"]));
    assert!(plan["next_run"].is_string(), "{plan}");

    let edit = ["edit", &id, "--every", "1h", "--select", "News", "--json"];
    let edited = json(&ta(&home, &edit));
    assert_eq!(edited["id"], id.as_str());
    assert_eq!(edited["cadence"], "every 1h");
    let listed = json(&ta(&home, &["list", "--json"]));
    let plans = listed["plans"].as_array().expect("plans");
    assert_eq!(plans.len(), 1);
    assert_eq!(plans[0]["check"]["selection"], serde_json::json!(["News"]));
    let state = &plans[0]["check_state"];
    for field in ["last_checked_at", "last_result", "last_error"] {
        assert_eq!(state.get(field), Some(&Value::Null), "{field}: {state}");
    }
    let out = ta(&home, &["list"]);
    let line = String::from_utf8_lossy(&out.stdout);
    assert!(line.contains("work News; not checked yet"), "{line}");
}

// See #13284: the same `plan add` twice from one thread lists one plan.
#[test]
fn a_repeated_add_from_one_thread_lists_one_plan() {
    let home = home();
    let args = [
        "add",
        "--assistant",
        "demo-a",
        "--instruction",
        "x",
        "--hourly",
        "--tz",
        "UTC",
        "--origin-thread",
        "thr_0123456789abcdef",
        "--json",
    ];
    let first = json(&ta(&home, &args));
    let second = json(&ta(&home, &args));
    assert_eq!(second["id"], first["id"]);
    let listed = json(&ta(&home, &["list", "--json"]));
    assert_eq!(
        listed["plans"].as_array().map(Vec::len),
        Some(1),
        "{listed}"
    );
}

/// A `plan add` with no thread link.
const UNLINKED: &[&str] = &[
    "add",
    "--assistant",
    "demo-a",
    "--instruction",
    "x",
    "--hourly",
    "--tz",
    "UTC",
    "--json",
];

fn listed(home: &TempDir) -> Option<usize> {
    json(&ta(home, &["list", "--json"]))["plans"]
        .as_array()
        .map(Vec::len)
}

// See #13284: the same `plan add` twice without a thread lists one plan.
#[test]
fn a_repeated_add_without_a_thread_lists_one_plan() {
    let home = home();
    let first = json(&ta(&home, UNLINKED));
    let second = json(&ta(&home, UNLINKED));
    assert_eq!(second["id"], first["id"]);
    assert_eq!(listed(&home), Some(1));
}

// See #13284: identical adds in separate processes at once make one plan.
#[test]
fn concurrent_identical_adds_make_one_plan() {
    let home = home();
    let children: Vec<_> = (0..8)
        .map(|_| {
            common::ta(&home)
                .arg("plan")
                .args(UNLINKED)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("spawn")
        })
        .collect();
    let ids: std::collections::HashSet<String> = children
        .into_iter()
        .map(|child| json(&child.wait_with_output().expect("wait"))["id"].to_string())
        .collect();
    assert_eq!(ids.len(), 1, "{ids:?}");
    assert_eq!(listed(&home), Some(1));
}

// See #13284: the default title repeats; another title is its own plan.
#[test]
fn another_title_makes_its_own_plan_and_the_default_title_repeats() {
    let home = home();
    let link: &[&str] = &["--origin-thread", "thr_0123456789abcdef"];
    for thread in [&[][..], link] {
        let add = |title: &[&str]| {
            let mut args = UNLINKED.to_vec();
            args.extend_from_slice(thread);
            args.extend_from_slice(title);
            json(&ta(&home, &args))["id"].clone()
        };
        let first = add(&[]);
        // The instruction `x` is also the title when none is given.
        assert_eq!(add(&["--title", "x"]), first, "{thread:?}");
        let other = add(&["--title", "Morning"]);
        assert_ne!(other, first, "{thread:?}");
        assert_eq!(add(&["--title", " Morning "]), other, "{thread:?}");
    }
    assert_eq!(listed(&home), Some(4));
}

// See #13284: a create equal to a paused plan exits 2 and names it.
#[test]
fn an_add_equal_to_a_paused_plan_exits_2_naming_it() {
    let home = home();
    let link: &[&str] = &["--origin-thread", "thr_0123456789abcdef"];
    for thread in [&[][..], link] {
        let mut args = UNLINKED.to_vec();
        args.extend_from_slice(thread);
        let plan = json(&ta(&home, &args));
        let id = plan["id"].as_str().expect("id");
        json(&ta(&home, &["pause", id, "--json"]));
        // With and without `--json`.
        let plain: Vec<&str> = args.iter().copied().filter(|a| *a != "--json").collect();
        for args in [&args, &plain] {
            let out = ta(&home, args);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(2), "{stderr}");
            assert!(out.stdout.is_empty(), "{:?}", out.stdout);
            assert!(stderr.contains(id), "{stderr}");
            assert!(stderr.contains("is paused"), "{stderr}");
        }
    }
    let plans = json(&ta(&home, &["list", "--json"]));
    let plans = plans["plans"].as_array().expect("plans");
    assert_eq!(plans.len(), 2);
    assert!(plans.iter().all(|p| p["state"] == "paused"), "{plans:?}");
}

// See #13284: an unreadable store prints no plan.
#[test]
fn an_add_to_an_unreadable_store_prints_no_plan() {
    let home = home();
    let store = store_of(&home, "demo-a");
    std::fs::create_dir_all(store.parent().expect("stores")).expect("stores");
    std::fs::write(&store, "not json\nnot json\n").expect("write");
    let out = ta(&home, UNLINKED);
    assert!(!out.status.success(), "{:?}", out.status);
    assert!(out.stdout.is_empty(), "{:?}", out.stdout);
    let text = std::fs::read_to_string(&store).expect("read");
    assert_eq!(text, "not json\nnot json\n");
}
