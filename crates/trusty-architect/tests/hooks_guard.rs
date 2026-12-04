//! #12599 PR 2: the secondary guard folded into the routed hooks binary.
//!
//! Each binary case builds a synthetic checkout (`ARCHITECT.md`, the users
//! directory at its default `local/users`) and runs the routed
//! `trusty-architect-hooks` with no verb beside
//! `trusty-architect-secondary-guard`, the binary the hook entries name
//! today, under the same clean environment.

use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use trusty_architect::hooks::rules::{Action, OnError, RuleError, RuleSet, load};
use trusty_architect::secondary::cli::WRAPPER_DENY;

const HOOKS: &str = env!("CARGO_BIN_EXE_trusty-architect-hooks");
const GUARD: &str = env!("CARGO_BIN_EXE_trusty-architect-secondary-guard");
const NOW: &str = "2026-11-30T12:00:00Z";
const REGISTRY: &str = r#"{"version": 1, "enabled": true, "users": [{"name": "zz", "status": "active",
  "channels": [{"kind": "g", "id": "sp"}], "sessions": ["tm-a"], "classes": ["research"]}]}"#;
const CONTEXT: &str = r#"{"request_id": "r1", "user": "zz", "channel": "g", "space": "sp",
  "received": "2026-11-30T11:59:00Z", "expires": "2026-11-30T12:14:00Z"}"#;
const AC3_ID: &str = "no-dialog-in-tm-architect";
const GUARD_ID: &str = "secondary-guard-pre-tool";

/// A checkout with a guard registry and, when `live`, a live `current.json`.
fn world(live: bool) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tmp");
    let w = dir.path().canonicalize().expect("canonical");
    std::fs::write(w.join("ARCHITECT.md"), "synthetic\n").expect("marker");
    std::fs::create_dir_all(w.join("local/users")).expect("users");
    std::fs::write(w.join("local/users/registry.json"), REGISTRY).expect("registry");
    if live {
        std::fs::write(w.join("local/users/current.json"), CONTEXT).expect("context");
    }
    (dir, w)
}

fn bin(exe: &str, args: &[&str], stdin: &str, w: &Path, env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .current_dir(w)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", w)
        .env("ARCHITECT_OWNER_NAME", "Ann")
        .env("SECONDARY_GUARD_NOW", NOW);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    {
        use std::io::Write as _;
        let mut pipe = child.stdin.take().expect("stdin");
        // The guard allows with no live context before it reads stdin.
        if let Err(e) = pipe.write_all(stdin.as_bytes()) {
            assert_eq!(e.kind(), std::io::ErrorKind::BrokenPipe, "stdin: {e}");
        }
    }
    child.wait_with_output().expect("wait")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn pre_tool(tool: &str) -> String {
    json!({"hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": {}}).to_string()
}

/// The routed hooks and the guard binary on twin worlds; (routed, named).
fn both(live: bool, payload: &str, guard_args: &[&str], env: &[(&str, &str)]) -> (Output, Output) {
    let (_a, a) = world(live);
    let (_b, b) = world(live);
    (
        bin(HOOKS, &[], payload, &a, env),
        bin(GUARD, guard_args, payload, &b, env),
    )
}

const PRE: [&str; 3] = ["pre-tool", "--role", "architect"];

/// Why: PR 2 of #12599: the routed binary must decide a tool call as the
/// `secondary-guard.sh pre-tool --role architect` entry does, and a data
/// allow must never let a guard deny through.
/// What: with a live context, a denied call (WebFetch) and an allowed one
/// (TodoWrite) print, through the router, byte for byte what the guard
/// binary prints; with an override allow-everything rule the WebFetch deny
/// is still printed alone. Exit is 0 throughout.
/// Test: this test.
#[test]
fn secondary_guard_runs_on_routed_pre_tool() {
    for (tool, denied) in [("WebFetch", true), ("TodoWrite", false)] {
        let (routed, named) = both(true, &pre_tool(tool), &PRE, &[]);
        assert_eq!(text(&routed.stdout), text(&named.stdout), "{tool}");
        assert_eq!(routed.status.code(), Some(0));
        let deny = text(&routed.stdout).contains(r#""permissionDecision": "deny""#);
        assert_eq!(deny, denied, "{tool}: {}", text(&routed.stdout));
    }
    let (_d, w) = world(true);
    let allow = json!({"schema_version": 1, "rules": [{
        "id": "allow-all", "event": "PreToolUse", "match": {"caller": "any"},
        "action": "allow", "message": "allowed", "on_error": "fail_open"}]});
    std::fs::create_dir_all(w.join("config")).expect("mkdir");
    std::fs::write(w.join("config/hook-rules.json"), allow.to_string()).expect("write");
    let routed = bin(HOOKS, &[], &pre_tool("WebFetch"), &w, &[]);
    let (_e, named_w) = world(true);
    let named = bin(GUARD, &PRE, &pre_tool("WebFetch"), &named_w, &[]);
    assert_eq!(text(&routed.stdout), text(&named.stdout));
}

/// Why: the plan keeps the guard's fail-closed policy and its deadline;
/// the live check is hang, crash, then deny.
/// What: a guard stalled on a held audit-log lock past
/// `SECONDARY_GUARD_TIMEOUT` prints the wrapper's SU-20 deny through the
/// router; a guard that faults (an unreadable clock) prints the same
/// fault deny the guard binary prints. Exit is 0 both ways.
/// Test: this test.
#[test]
fn a_hung_or_faulting_guard_denies_through_the_router() {
    let (_d, w) = world(true);
    let held = std::fs::File::create(w.join("local/users/audit.jsonl")).expect("audit");
    // SAFETY: the fd belongs to `held`, open until the end of this block.
    assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX) }, 0);
    let hung = bin(
        HOOKS,
        &[],
        &pre_tool("TodoWrite"),
        &w,
        &[("SECONDARY_GUARD_TIMEOUT", "0.3")],
    );
    drop(held);
    assert_eq!(
        (text(&hung.stdout), hung.status.code()),
        (WRAPPER_DENY.to_owned(), Some(0))
    );
    let bad_clock = [("SECONDARY_GUARD_NOW", "not a time")];
    let (routed, named) = both(true, &pre_tool("TodoWrite"), &PRE, &bad_clock);
    assert!(
        text(&named.stdout).contains("fault, denied"),
        "{}",
        text(&named.stdout)
    );
    assert_eq!(text(&routed.stdout), text(&named.stdout));
    assert_eq!(routed.status.code(), Some(0));
}

/// Why: PR 2 of #12599: the `secondary-guard.sh prompt` entry folds in
/// too, and a prompt hook never blocks the turn (fail open).
/// What: a staged message is promoted and the guard binary's context ends
/// the router's merged context; when promotion fails (the context path is
/// a directory) the router injects no guard context, exits 0 and passes
/// the guard's stderr line on.
/// Test: this test.
#[test]
fn the_routed_prompt_runs_the_guard_prompt_and_fails_open() {
    let pending =
        r#"{"request_id": "r1", "user": "zz", "channel": "g", "space": "sp", "text": "hi"}"#;
    let payload = json!({"hook_event_name": "UserPromptSubmit", "prompt": "go"}).to_string();
    let (_a, a) = world(false);
    let (_b, b) = world(false);
    for w in [&a, &b] {
        std::fs::write(w.join("local/users/pending.json"), pending).expect("pending");
    }
    let routed = bin(HOOKS, &[], &payload, &a, &[]);
    let named = bin(GUARD, &["prompt"], &payload, &b, &[]);
    // The pending-answers built-in adds its own context on this event, and
    // the router folds both into one document (`route::merge`).
    let context = |o: &Output, w: &Path| {
        let v: Value = serde_json::from_slice(&o.stdout).unwrap_or(Value::Null);
        let ctx = v["hookSpecificOutput"]["additionalContext"].as_str();
        ctx.unwrap_or_default()
            .replace(&*w.to_string_lossy(), "<W>")
    };
    let guard_ctx = context(&named, &b);
    assert!(guard_ctx.contains("[SECONDARY USER zz"), "{guard_ctx}");
    let routed_ctx = context(&routed, &a);
    assert!(routed_ctx.ends_with(&guard_ctx), "{routed_ctx}");
    assert_eq!(routed.status.code(), Some(0));

    let (_c, c) = world(false);
    std::fs::write(c.join("local/users/pending.json"), pending).expect("pending");
    std::fs::create_dir(c.join("local/users/current.json")).expect("dir");
    let out = bin(HOOKS, &[], &payload, &c, &[]);
    assert_eq!(out.status.code(), Some(0));
    assert!(
        !text(&out.stdout).contains("SECONDARY USER"),
        "{}",
        text(&out.stdout)
    );
    assert!(
        text(&out.stderr).contains("secondary-guard prompt: IsADirectoryError"),
        "{}",
        text(&out.stderr)
    );
}

fn rule(id: &str, event: &str, when: Value, action: &str, on_error: &str) -> Value {
    json!({"id": id, "event": event, "match": when, "action": action,
           "message": format!("{id} override"), "on_error": on_error})
}

fn guard_rule(when: Value, on_error: &str) -> Value {
    let mut r = rule(GUARD_ID, "PreToolUse", when, "run", on_error);
    r["run"] = json!("secondary_guard");
    r
}

/// Why: #12599 checklist: a same-id override must not weaken an embedded
/// deny, nor switch the fail-closed guard to fail open, silently.
/// What: each weakening replacement (a deny turned into context, a deny
/// narrowed by an input pattern, the guard turned `fail_open` or narrowed
/// to the main caller) keeps the embedded rule and warns naming the id,
/// while a new rule in the same file still loads; a reworded deny and a
/// reworded guard replace the embedded rules with no warning.
/// Test: this test.
#[test]
fn a_same_id_override_cannot_weaken_a_deny_or_the_guard() {
    let dir = tempfile::tempdir().expect("tmp");
    let (embedded, _) = load(Some(dir.path()));
    let find = |s: &RuleSet, id: &str| s.rules.iter().find(|r| r.id == id).cloned();
    let ac3_when =
        json!({"tool": "AskUserQuestion", "session_name": "tm-architect", "caller": "main"});
    let mut narrowed = ac3_when.clone();
    narrowed["tool_input_regex"] = json!("never");
    let weak = [
        (
            AC3_ID,
            rule(
                AC3_ID,
                "PreToolUse",
                ac3_when.clone(),
                "context",
                "fail_open",
            ),
        ),
        (
            AC3_ID,
            rule(AC3_ID, "PreToolUse", narrowed, "deny", "fail_open"),
        ),
        (GUARD_ID, guard_rule(json!({"caller": "any"}), "fail_open")),
        (
            GUARD_ID,
            guard_rule(json!({"caller": "main"}), "fail_closed"),
        ),
    ];
    let cfg = dir.path().join("config");
    std::fs::create_dir_all(&cfg).expect("mkdir");
    let extra = rule(
        "extra",
        "Stop",
        json!({"caller": "any"}),
        "deny",
        "fail_open",
    );
    for (id, r) in weak {
        let doc = json!({"schema_version": 1, "rules": [r, extra]});
        std::fs::write(cfg.join("hook-rules.json"), doc.to_string()).expect("write");
        let (s, warn) = load(Some(dir.path()));
        let warn = warn.unwrap_or_default();
        assert!(
            warn.contains("would weaken") && warn.contains(id),
            "{id}: {warn:?}"
        );
        let kept = find(&s, id).expect("kept");
        let was = find(&embedded, id).expect("embedded");
        assert_eq!(
            (kept.action, kept.on_error, &kept.message, &kept.when),
            (was.action, was.on_error, &was.message, &was.when),
            "{id}"
        );
        assert!(find(&s, "extra").is_some(), "{id}: new rule dropped");
    }
    let reworded = [
        rule(AC3_ID, "PreToolUse", ac3_when, "deny", "fail_open"),
        guard_rule(json!({"caller": "any"}), "fail_closed"),
    ];
    let doc = json!({"schema_version": 1, "rules": reworded});
    std::fs::write(cfg.join("hook-rules.json"), doc.to_string()).expect("write");
    let (s, warn) = load(Some(dir.path()));
    assert_eq!(warn, None);
    for id in [AC3_ID, GUARD_ID] {
        let r = find(&s, id).expect(id);
        assert_eq!(r.message, format!("{id} override"));
    }
    let guard = find(&s, GUARD_ID).expect("guard");
    assert_eq!(
        (guard.action, guard.on_error),
        (Action::Run, OnError::FailClosed)
    );
}

/// Why: the guard has a PreToolUse and a prompt command, nothing else.
/// What: a `secondary_guard` run rule on PostToolUse or Stop refuses the
/// file as invalid, naming the limit. Test: this test.
#[test]
fn secondary_guard_runs_only_on_pre_tool_and_prompt() {
    for event in ["PostToolUse", "Stop"] {
        let mut r = rule("g", event, json!({"caller": "any"}), "run", "fail_open");
        r["run"] = json!("secondary_guard");
        let doc = json!({"schema_version": 1, "rules": [r]}).to_string();
        let e = RuleSet::parse(&doc, "f").expect_err(event);
        assert!(
            matches!(&e, RuleError::Invalid { msg, .. } if msg.contains("secondary_guard runs on")),
            "{event}: {e}"
        );
    }
}
