//! #13886: the program of the two hooks of a separate run, as Claude Code runs it.
//!
//! Why: the program must deny in time and with one text, whatever happens, and
//! nothing on its command line may change that (SPEC SU-20).
//! What: each test writes a record by hand and runs the real binary on it.
//! None needs an answer within the program's 4 s: they expect a denial, or try
//! again in a new world.
//! Test: this file.

mod secondary_run_support;

use std::fs::File;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use secondary_run_support::{DENY, Ran, SESSION, World, at, read_call};

const RID: &str = "r1";
/// How often a test asks for an answer that the time limit could deny.
const TRIES: usize = 10;

fn running() -> World {
    let w = World::new();
    w.running(RID);
    w
}

/// Holds the exclusive `flock` of `path` until the file drops.
fn hold(path: &Path) -> File {
    let file = File::open(path).unwrap();
    // SAFETY: the fd belongs to `file`, open for this call.
    assert_eq!(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) }, 0);
    file
}

fn with(mut v: Value, key: &str, to: Value) -> Value {
    v[key] = to;
    v
}

/// Whether the program, with `env`, allows the listed file.
fn allows(env: &[(&str, &str)]) -> bool {
    (0..TRIES).any(|_| {
        let w = running();
        let input = read_call(&w.facts(RID)).to_string();
        let ran = w.hook_with(env, "run-tool", RID, &input);
        ran.code == Some(0) && ran.out.is_empty() && w.last_code(RID) == "allowed"
    })
}

/// Whether the program, with `env`, prepares a run.
fn prepares(env: &[(&str, &str)]) -> bool {
    let input = json!({"hook_event_name": "SessionStart", "session_id": SESSION}).to_string();
    (0..TRIES).any(|_| {
        let w = World::new();
        w.prepared(RID);
        let ran = w.hook_with(env, "run-start", RID, &input);
        ran.code == Some(0) && Path::new(&w.facts(RID)).exists() && w.guard_rows(RID).len() == 1
    })
}

#[test]
fn the_real_program_allows_a_listed_file() {
    assert!(allows(&[]));
}

#[test]
fn the_real_program_prepares_a_run() {
    assert!(prepares(&[]));
}

/// Why: Rust gives a thread without a size of its own the one in this variable.
/// Too small a stack could end the program with a code that is no denial.
/// What: a stack no machine can give would stop every thread that used it, so
/// both commands work only when neither uses it.
/// Test: this test.
#[test]
fn a_stack_size_in_the_environment_changes_nothing() {
    let env = [("RUST_MIN_STACK", "4611686018427387904")];
    assert!(allows(&env));
    assert!(prepares(&env));
}

/// Why: Claude Code reads a hook without output as "go on".
/// What: nobody can read the denial, so the program exits 2, which blocks the
/// call. Its output closes before it gets its input, so the order is fixed.
/// Test: this test.
#[test]
fn a_denial_that_cannot_be_printed_exits_two() {
    let w = running();
    let users = w.users.to_str().unwrap();
    let mut child = w.spawn(&[], &["run-tool", "--users", users, "--request", RID]);
    drop(child.stdout.take());
    let _ = child.stdin.take().unwrap().write_all(b"{nope");
    let out = child.wait_with_output().unwrap();
    // The usage error of an unknown command also exits 2, with a text.
    assert_eq!((out.status.code(), out.stderr), (Some(2), Vec::new()));
}

#[test]
fn a_faulty_start_exits_one_with_one_line() {
    let w = World::new();
    w.prepared(RID);
    let users = w.users.to_str().unwrap();
    for ran in [
        w.hook("run-start", RID, "{nope"),
        w.hook("run-start", "r2", "{}"),
        w.program(&["run-start"], "{}"),
        w.program(
            &["run-start", "--users", users, "--request", RID, "--x"],
            "{}",
        ),
    ] {
        let want = Ran {
            code: Some(1),
            out: String::new(),
            err: "The run was not prepared.\n".to_owned(),
        };
        assert_eq!(ran, want);
    }
}

/// Why: the text of a denial reaches the secondary user through the answer.
/// What: one denial per reason; each prints the same bytes and nothing else.
/// Test: this test.
#[test]
fn every_denial_prints_the_same_bytes() {
    let good = |w: &World| read_call(&w.facts(RID)).to_string();
    let read = |w: &World| w.hook("run-tool", RID, &good(w));
    let mut ran: Vec<(&str, Ran)> = Vec::new();
    let w = running();
    let facts = w.facts(RID);
    for (name, input) in [
        ("path", read_call("/etc/hosts").to_string()),
        (
            "tool",
            with(read_call(&facts), "tool_name", json!("Bash")).to_string(),
        ),
        (
            "session",
            with(read_call(&facts), "session_id", json!("s2")).to_string(),
        ),
        ("no input", String::new()),
        ("broken input", "{nope".to_owned()),
        ("a list", "[]".to_owned()),
        (
            "no object",
            with(read_call(&facts), "tool_input", json!([])).to_string(),
        ),
    ] {
        ran.push((name, w.hook("run-tool", RID, &input)));
    }
    // In a new world: five denials suspend the user, and would hide this reason.
    let w = running();
    let long = " ".repeat(1024 * 1024) + &good(&w);
    ran.push(("too long", w.hook("run-tool", RID, &long)));
    let w = running();
    ran.push(("no record", w.hook("run-tool", "r2", &good(&w))));
    ran.push(("bad id", w.hook("run-tool", "../runs/r1", &good(&w))));
    let users = w.users.to_str().unwrap();
    for args in [
        &["run-tool"][..],
        &["run-tool", "--help"],
        &["run-tool", "--users", users],
        &["run-tool", "--request", RID, "--users", users],
        &["run-tool", "--users", users, "--request", RID, "--x"],
        &["run-tool", "--users", "users", "--request", RID],
        &["run-tool", "--users", "/none", "--request", RID],
    ] {
        ran.push(("arguments", w.program(args, &good(&w))));
    }
    std::fs::remove_file(w.state(RID).join("guard.jsonl")).unwrap();
    ran.push(("no run log", read(&w)));
    let w = World::new();
    w.running_with(RID, "expires", json!(at(-2)));
    ran.push(("expired", read(&w)));
    let w = running();
    std::fs::write(w.users.join("burst.json"), "{").unwrap();
    ran.push(("suspended", read(&w)));
    for (name, got) in ran {
        let want = Ran {
            code: Some(0),
            out: DENY.to_owned(),
            err: String::new(),
        };
        assert_eq!(got, want, "{name}");
    }
}

/// Why: an allow row for a call that the time limit denied would let a later
/// reader believe the call went on.
/// What: the shared log stays locked for the whole call; the denial comes from
/// the limit, and no row is in the run's log.
/// Test: this test.
#[test]
fn a_time_out_denies_and_leaves_no_allow_row() {
    let w = running();
    let log = w.users.join("audit.jsonl");
    std::fs::write(&log, "").unwrap();
    let held = hold(&log);
    let from = Instant::now();
    let ran = w.hook("run-tool", RID, &read_call(&w.facts(RID)).to_string());
    let took = from.elapsed();
    assert_eq!(ran.out, DENY);
    // Only the lower bound is exact: a busy machine can take longer.
    let bounds = Duration::from_secs(4)..Duration::from_secs(60);
    assert!(bounds.contains(&took), "{took:?}");
    assert_eq!((ran.code, ran.err.as_str()), (Some(0), ""));
    drop(held);
    assert_eq!(w.guard_rows(RID), Vec::<Value>::new());
}

#[test]
fn a_held_users_lock_denies() {
    let w = running();
    let held = hold(&w.users);
    w.hook("run-tool", RID, &read_call(&w.facts(RID)).to_string())
        .denied();
    drop(held);
    assert!(w.guard_rows(RID).is_empty() && w.audit_rows().is_empty());
}
