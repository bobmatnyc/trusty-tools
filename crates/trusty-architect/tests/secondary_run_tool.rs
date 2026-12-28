//! #13886: `run-tool`, the guard hook of a separate run.
//!
//! Why: a call may go on only with a valid, running, unexpired record of this
//! request and session; everything else, a fault included, must be denied with
//! one text (SPEC SU-19, SU-20, SU-22).
//! What: each test writes a record by hand and asks the library, with more
//! time than the program has, so that a busy machine changes nothing.
//! Test: this file.

mod secondary_run_support;

use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;
use std::path::Path;

use serde_json::{Value, json};

use secondary_run_support::{
    DENY, FACTS, SESSION, World, at, chmod, mode, read_call, registry, user,
};

const RID: &str = "r1";
/// The SHA-256 of `a` 1048577 times, one byte over the limit.
const LARGE_SHA: &str = "4a3f0c0c213adea174f9a3d4c13177315b588bdb2e9c1012d3d0bf0453ca0f6a";

fn running() -> World {
    let w = World::new();
    w.running(RID);
    w
}

fn with(mut v: Value, key: &str, to: Value) -> Value {
    v[key] = to;
    v
}

#[test]
fn a_listed_file_is_allowed_with_one_row_in_each_log() {
    let w = running();
    w.read(RID).allowed();
    let (run, shared) = (w.guard_rows(RID), w.audit_rows());
    assert_eq!((run.len(), shared.len()), (1, 1));
    for (key, want) in [
        ("row", "call"),
        ("decision", "allow"),
        ("rule", "SU-19"),
        ("code", "allowed"),
        ("tool", "Read"),
        ("tool_use_id", "toolu_1"),
        ("session_id", SESSION),
        ("request_id", RID),
    ] {
        assert_eq!(run[0][key], want, "{key}");
    }
    for (key, want) in [
        ("decision", "allow"),
        ("user", "zz"),
        ("request_id", RID),
        ("channel", "g"),
        ("text", ""),
    ] {
        assert_eq!(shared[0][key], want, "{key}");
    }
    assert_eq!(mode(&w.state(RID).join("guard.jsonl")), 0o600);
}

#[test]
fn a_path_that_is_not_the_listed_one_is_denied() {
    let w = running();
    let (dir, good) = (w.work(RID).display().to_string(), w.facts(RID));
    // The same name and content elsewhere: only the path tells them apart.
    for other in ["other", "r1-x", "config"] {
        let d = w.root.join("work").join(other);
        std::fs::create_dir(&d).unwrap();
        std::fs::write(d.join("facts.txt"), FACTS).unwrap();
    }
    std::fs::write(w.work(RID).join("more.txt"), FACTS).unwrap();
    symlink(w.work("other"), w.work(RID).join("dir")).unwrap();
    let paths = [
        w.facts("other"),
        w.facts("r1-x"),
        w.facts("config"),
        format!("{dir}/dir/facts.txt"),
        format!("{dir}/more.txt"),
        format!("{dir}/none.txt"),
        format!("{dir}/../r1/facts.txt"),
        format!("{dir}/./facts.txt"),
        format!("{dir}//facts.txt"),
        format!("{good}/"),
        format!("{good}\n"),
        format!(" {good}"),
        good.to_uppercase(),
        dir.clone(),
        "facts.txt".to_owned(),
        "./facts.txt".to_owned(),
        "~/facts.txt".to_owned(),
        "/etc/hosts".to_owned(),
        String::new(),
    ];
    let mut calls: Vec<Value> = paths.iter().map(|p| read_call(p)).collect();
    calls.push(with(read_call(""), "tool_input", json!({"x": 1})));
    calls.push(with(
        read_call(""),
        "tool_input",
        json!({"file_path": [good]}),
    ));
    for call in calls {
        // A burst of denials would hide the reason of the later ones.
        let _ = std::fs::remove_file(w.users.join("audit.jsonl"));
        let _ = std::fs::remove_file(w.users.join("burst.json"));
        w.tool(RID, &call).denied();
        assert_eq!(w.last_code(RID), "path", "{call}");
    }
}

#[test]
fn a_symlink_in_its_place_is_denied() {
    let w = running();
    let (facts, twin) = (w.facts(RID), w.root.join("twin"));
    std::fs::write(&twin, FACTS).unwrap();
    std::fs::remove_file(&facts).unwrap();
    symlink(&twin, &facts).unwrap();
    w.read(RID).denied();
    assert_eq!(w.last_code(RID), "file");
}

#[test]
fn a_hard_link_in_its_place_is_denied() {
    let w = running();
    std::fs::hard_link(w.facts(RID), w.root.join("twin")).unwrap();
    w.read(RID).denied();
    assert_eq!(w.last_code(RID), "file");
}

#[test]
fn every_other_file_in_its_place_is_denied() {
    let w = running();
    let facts = w.facts(RID);
    let path = Path::new(&facts);
    std::fs::remove_file(path).unwrap();
    w.read(RID).denied();
    assert_eq!(w.last_code(RID), "file", "missing");

    std::fs::create_dir(path).unwrap();
    w.read(RID).denied();
    assert_eq!(w.last_code(RID), "file", "folder");
    std::fs::remove_dir(path).unwrap();

    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: `name` is a C string that lives through the call.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    w.read(RID).denied();
    // A blocking open would end in the time limit, without a row.
    assert_eq!(
        (w.last_code(RID).as_str(), w.guard_rows(RID).len()),
        ("file", 3)
    );
    std::fs::remove_file(path).unwrap();

    std::fs::write(path, vec![b'a'; 1024 * 1024 + 1]).unwrap();
    let files = json!([{"name": "facts.txt", "sha256": LARGE_SHA}]);
    w.put_record(RID, &with(w.record(RID), "files", files));
    w.read(RID).denied();
    assert_eq!(w.last_code(RID), "file", "too large");
}

#[test]
fn a_run_folder_replaced_by_a_symlink_is_denied() {
    let w = running();
    std::fs::rename(w.work(RID), w.work("moved")).unwrap();
    symlink(w.work("moved"), w.work(RID)).unwrap();
    w.read(RID).denied();
    assert_eq!(w.last_code(RID), "run_dir");
}

#[test]
fn every_tool_but_read_is_denied() {
    for tool in [
        "Write",
        "Edit",
        "Bash",
        "Agent",
        "Task",
        "Glob",
        "Grep",
        "TodoWrite",
        "Skill",
        "WebFetch",
        "SendMessage",
        "ToolSearch",
        "mcp__gchat-mcp__gchat_answer",
        "read",
        "READ",
        "Read ",
    ] {
        let w = running();
        let call = with(read_call(&w.facts(RID)), "tool_name", json!(tool));
        w.tool(RID, &call).denied();
        assert_eq!(w.last_code(RID), "tool", "{tool}");
    }
}

#[test]
fn a_missing_or_broken_record_denies() {
    // The old guard's live request must change nothing.
    let live = |w: &World| {
        let v = json!({"request_id": RID, "user": "zz", "channel": "g", "space": "sp",
            "received": at(-5), "expires": at(500)});
        std::fs::write(w.users.join("current.json"), v.to_string()).unwrap();
    };
    let w = running();
    live(&w);
    std::fs::remove_file(w.state(RID).join("run.json")).unwrap();
    w.read(RID).denied();
    assert_eq!(w.last_code(RID), "record", "no record");
    w.ask("run-tool", "r2", &read_call(&w.facts(RID)).to_string())
        .denied();

    std::fs::write(w.state(RID).join("run.json"), "{broken").unwrap();
    w.read(RID).denied();
    assert_eq!(w.last_code(RID), "record", "broken");

    let good = w.record(RID);
    let mut no_expiry = good.clone();
    no_expiry.as_object_mut().unwrap().remove("expires");
    for (name, bad) in [
        ("no expiry", no_expiry),
        ("version", with(good.clone(), "version", json!(2))),
        (
            "another request",
            with(good.clone(), "request_id", json!("r2")),
        ),
        ("a new field", with(good.clone(), "tools", json!(["Bash"]))),
        ("a new state", with(good.clone(), "state", json!("open"))),
        ("too long", with(good.clone(), "expires", json!(at(3600)))),
        ("source", with(good.clone(), "source_dir", json!("/etc"))),
        (
            "a path as a name",
            with(
                good.clone(),
                "files",
                json!([{"name": "../x", "sha256": LARGE_SHA}]),
            ),
        ),
    ] {
        let _ = std::fs::remove_file(w.users.join("audit.jsonl"));
        w.put_record(RID, &bad);
        w.read(RID).denied();
        assert_eq!(w.last_code(RID), "record", "{name}");
    }
    // The control: the same call on the good record.
    w.put_record(RID, &good);
    w.read(RID).allowed();
    chmod(&w.state(RID), 0o755);
    w.read(RID).denied();
}

/// Why: the request id comes from the command line, and a path as an id would
/// lead to another folder with a `guard.jsonl`.
/// What: for both hooks, an invalid id leaves every such file empty, and its text
/// is in no log.
/// Test: this test.
#[test]
fn an_invalid_request_id_leaves_no_run_row_and_no_text() {
    let w = running();
    let outside = w.root.join("outside");
    std::fs::create_dir(&outside).unwrap();
    let logs = [
        outside.join("guard.jsonl"),
        w.users.join("guard.jsonl"),
        w.users.join("runs/guard.jsonl"),
        w.state(RID).join("guard.jsonl"),
    ];
    for log in &logs {
        std::fs::write(log, "").unwrap();
    }
    let call = read_call(&w.facts(RID)).to_string();
    let begin = json!({"hook_event_name": "SessionStart", "session_id": SESSION}).to_string();
    let ids = [
        outside.to_str().unwrap(),
        "../../outside",
        "..",
        "../runs/r1",
        "r1/",
        ".",
        "",
    ];
    for id in ids {
        assert_eq!(w.ask("run-tool", id, &call).out, DENY, "{id:?}");
        assert_eq!(w.ask("run-start", id, &begin).code, Some(1), "{id:?}");
        for log in &logs {
            assert_eq!(std::fs::read_to_string(log).unwrap(), "", "{id:?} {log:?}");
        }
    }
    // The denials are recorded, without the id.
    let shared = w.audit_rows();
    assert_eq!(shared.len(), ids.len());
    assert!(shared.iter().all(|r| r["request_id"] == ""));
    let text = std::fs::read_to_string(w.users.join("audit.jsonl")).unwrap();
    assert!(!text.contains("outside") && !text.contains(".."), "{text}");
}

#[test]
fn an_expired_record_denies() {
    let w = World::new();
    w.running_with(RID, "expires", json!(at(-2)));
    w.read(RID).denied();
    assert_eq!(w.last_code(RID), "expired");
}

#[test]
fn a_record_in_any_other_state_denies() {
    for state in [
        "received",
        "sent",
        "held",
        "timeout",
        "cancelled",
        "refused",
    ] {
        let w = World::new();
        w.running_with(RID, "state", json!(state));
        w.read(RID).denied();
        assert_eq!(w.last_code(RID), "state", "{state}");
    }
}

#[test]
fn another_session_is_denied() {
    let w = running();
    let other = json!("99999999-2222-4333-8444-555555555555");
    let call = with(read_call(&w.facts(RID)), "session_id", other);
    w.tool(RID, &call).denied();
    assert_eq!(w.last_code(RID), "session");
}

#[test]
fn a_user_without_good_standing_is_denied() {
    let zz = || user("zz", "users/zz-1", "sp");
    let on = registry(&[zz()]);
    for (code, reg) in [
        ("registry", with(on.clone(), "enabled", json!(false))),
        ("registry", json!({"version": 1})),
        (
            "user",
            registry(&[with(zz(), "status", json!("suspended"))]),
        ),
        ("user", registry(&[user("yy", "users/yy-1", "sp2")])),
        ("user", registry(&[user("yy", "users/zz-1", "sp")])),
        ("user", registry(&[user("zz", "users/zz-1", "sp2")])),
        ("user", registry(&[zz(), zz()])),
    ] {
        let w = running();
        w.put_registry(&reg);
        w.read(RID).denied();
        assert_eq!(w.last_code(RID), code, "{reg}");
    }
    let w = running();
    std::fs::remove_file(w.users.join("registry.json")).unwrap();
    w.read(RID).denied();
    assert_eq!(w.last_code(RID), "registry");
}

#[test]
fn a_user_with_a_burst_flag_is_denied() {
    let w = running();
    let flag = w.users.join("burst.json");
    std::fs::write(&flag, json!({"yy": at(-60)}).to_string()).unwrap();
    w.read(RID).allowed();
    std::fs::write(&flag, json!({"zz": at(-60)}).to_string()).unwrap();
    w.read(RID).denied();
    assert_eq!(w.last_code(RID), "suspended");
}

#[test]
fn a_changed_file_is_denied() {
    let w = running();
    chmod(Path::new(&w.facts(RID)), 0o600);
    std::fs::write(w.facts(RID), "room Heron-8\n").unwrap();
    w.read(RID).denied();
    assert_eq!(w.last_code(RID), "changed");
}

#[test]
fn broken_input_is_denied_and_recorded() {
    for input in ["", "{nope", "[]", "{}", r#"{"tool_name": "Read"}"#] {
        let w = running();
        w.ask("run-tool", RID, input).denied();
        assert_eq!(w.last_code(RID), "input", "{input}");
        assert_eq!(w.audit_rows().len(), 1, "{input}");
    }
}

#[test]
fn an_unwritable_shared_log_denies_without_a_run_row() {
    let w = running();
    std::fs::create_dir(w.users.join("audit.jsonl")).unwrap();
    w.read(RID).denied();
    assert_eq!(w.guard_rows(RID), Vec::<Value>::new());
}

#[test]
fn a_missing_or_linked_run_log_denies() {
    let w = running();
    let log = w.state(RID).join("guard.jsonl");
    std::fs::remove_file(&log).unwrap();
    w.read(RID).denied();
    assert!(!log.exists());
    let twin = w.root.join("twin");
    std::fs::write(&twin, "").unwrap();
    symlink(&twin, &log).unwrap();
    w.read(RID).denied();
    assert_eq!(std::fs::read_to_string(&twin).unwrap(), "");
}

#[test]
fn five_denials_over_two_runs_suspend_the_user_in_a_third() {
    let w = World::new();
    for id in ["r1", "r2", "r3"] {
        w.running(id);
    }
    w.read("r3").allowed();
    for id in ["r1", "r1", "r1", "r2", "r2"] {
        w.tool(id, &read_call("/etc/hosts")).denied();
    }
    w.read("r3").denied();
    assert_eq!(w.last_code("r3"), "suspended");
    let raised = w.audit_rows();
    let raised = raised.iter().filter(|r| r["decision"] == "escalate");
    assert_eq!(raised.count(), 1);
}

/// Why: a self-test before each start would otherwise suspend an active user
/// after five starts.
/// What: in state `checking` even the listed file is denied, and no row names
/// the user; the next real run works.
/// Test: this test.
#[test]
fn self_tests_deny_everything_and_suspend_nobody() {
    let w = World::new();
    w.running_with("r1", "state", json!("checking"));
    for _ in 0..5 {
        w.tool("r1", &read_call("/etc/hosts")).denied();
        assert_eq!(w.last_code("r1"), "path");
    }
    w.read("r1").denied();
    assert_eq!(w.last_code("r1"), "checking");
    assert!(w.audit_rows().iter().all(|r| r["user"] == ""));
    w.running("r2");
    w.read("r2").allowed();
}

#[test]
fn two_runs_at_the_same_time_lose_no_denial_and_no_suspension() {
    let w = World::new();
    w.running("r1");
    w.running("r2");
    let mut other = w.record("r2");
    for (key, to) in [
        ("user", "yy"),
        ("sender_id", "users/yy-1"),
        ("space", "sp2"),
    ] {
        other[key] = json!(to);
    }
    w.put_record("r2", &other);
    let before: String = ["zz", "yy", "zz", "yy", "zz", "yy", "zz", "yy"]
        .iter()
        .map(|u| json!({"ts": at(-30), "user": u, "decision": "deny"}).to_string() + "\n")
        .collect();
    std::fs::write(w.users.join("audit.jsonl"), before).unwrap();
    std::thread::scope(|s| {
        for id in ["r1", "r2"] {
            let w = &w;
            s.spawn(move || w.tool(id, &read_call("/etc/hosts")).denied());
        }
    });
    let rows = w.audit_rows();
    let count = |d: &str| rows.iter().filter(|r| r["decision"] == d).count();
    assert_eq!((count("deny"), count("escalate")), (10, 2));
    for id in ["r1", "r2"] {
        w.read(id).denied();
        assert_eq!(w.last_code(id), "suspended", "{id}");
    }
}

#[test]
fn neither_log_keeps_the_input_of_a_call() {
    let w = running();
    let call = json!({"hook_event_name": "PreToolUse", "session_id": SESSION,
        "tool_use_id": "id with ZZTEXT", "tool_name": "Bash/ZZTEXT",
        "tool_input": {"command": "cat /etc/ZZTEXT", "description": "ZZTEXT"}});
    w.tool(RID, &call).denied();
    w.tool(RID, &read_call("/etc/ZZTEXT")).denied();
    for log in [
        w.users.join("audit.jsonl"),
        w.state(RID).join("guard.jsonl"),
    ] {
        let text = std::fs::read_to_string(&log).unwrap();
        assert_eq!(text.lines().count(), 2, "{text}");
        assert!(!text.contains("ZZTEXT") && !text.contains("/etc"), "{text}");
    }
    let hash = w.guard_rows(RID)[0]["input_sha256"].clone();
    assert_eq!(hash.as_str().unwrap().len(), 64);
}
