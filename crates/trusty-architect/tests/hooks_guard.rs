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

fn command(exe: &str, args: &[&str], w: &Path, env: &[(&str, &str)]) -> Command {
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
    cmd
}

fn bin(exe: &str, args: &[&str], stdin: &str, w: &Path, env: &[(&str, &str)]) -> Output {
    let mut child = command(exe, args, w, env)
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

/// `exe` with a directory as stdin, so every read fails (EISDIR).
fn bin_unreadable(exe: &str, args: &[&str], w: &Path) -> Output {
    let dir = std::fs::File::open(w).expect("open dir");
    command(exe, args, w, &[])
        .stdin(Stdio::from(dir))
        .output()
        .expect("run")
}

/// Why: #12599 critic HIGH: input the router cannot route must not slip
/// past the fail-closed guard.
/// What: with a live context, a payload with no `hook_event_name`, non-JSON
/// stdin, a JSON array and an unrouted event print, through the router,
/// byte for byte the standalone guard's deny (SU-20 for a malformed call),
/// and unreadable stdin prints the wrapper deny as the guard binary does;
/// with no live context each input is allowed (empty stdout). Exit is 0
/// throughout.
/// Test: this test.
#[test]
fn unroutable_input_meets_the_guard_like_the_standalone_binary() {
    let inputs = [
        r#"{"tool_input":{}}"#,
        "not json",
        "[1, 2]",
        r#"{"hook_event_name": "Notification", "tool_input": {}}"#,
    ];
    // Every case is checked before the assert, so one run shows each miss.
    let mut miss = Vec::new();
    for input in inputs {
        let (routed, named) = both(true, input, &PRE, &[]);
        let want = text(&named.stdout);
        assert!(
            want.contains(r#""permissionDecision": "deny""#),
            "{input}: {want}"
        );
        if (text(&routed.stdout), routed.status.code()) != (want, Some(0)) {
            miss.push(format!("live {input}: {:?}", text(&routed.stdout)));
        }
        let (idle, _) = both(false, input, &PRE, &[]);
        if (text(&idle.stdout), idle.status.code()) != (String::new(), Some(0)) {
            miss.push(format!("idle {input}: {:?}", text(&idle.stdout)));
        }
    }
    let (_a, a) = world(true);
    let (_b, b) = world(true);
    let named = bin_unreadable(GUARD, &PRE, &b);
    assert_eq!(text(&named.stdout), WRAPPER_DENY);
    let routed = bin_unreadable(HOOKS, &[], &a);
    let got = (text(&routed.stdout), routed.status.code());
    if got != (WRAPPER_DENY.to_owned(), Some(0))
        || !text(&routed.stderr).contains("cannot read stdin")
    {
        miss.push(format!("live unreadable stdin: {:?}", got.0));
    }
    let (_c, c) = world(false);
    let idle = bin_unreadable(HOOKS, &[], &c);
    if !idle.stdout.is_empty() {
        miss.push(format!("idle unreadable stdin: {:?}", text(&idle.stdout)));
    }
    assert!(miss.is_empty(), "{miss:#?}");
}

/// Why: #12599 critic: the guard's deadline must hold end to end; a hung
/// tmux session lookup for the AskUserQuestion rule must not push the
/// guard past it.
/// What: tmux is a stand-in that sleeps 30 s; an AskUserQuestion call from
/// the main thread with no payload session and a live guard context, under
/// `SECONDARY_GUARD_TIMEOUT=1`, is denied and the process exits within the
/// 1 s deadline plus 700 ms of slack.
/// Test: this test.
#[test]
fn a_hung_tmux_lookup_still_denies_within_the_guard_deadline() {
    use std::os::unix::fs::PermissionsExt;
    let (_d, w) = world(true);
    let fake = w.join("fakebin");
    std::fs::create_dir(&fake).expect("mkdir");
    let tmux = fake.join("tmux");
    std::fs::write(&tmux, "#!/bin/sh\nexec sleep 30\n").expect("write");
    std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let path = format!(
        "{}:{}",
        fake.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let ask = json!({"hook_event_name": "PreToolUse", "tool_name": "AskUserQuestion",
                     "tool_input": {"questions": []}})
    .to_string();
    let env = [
        ("PATH", path.as_str()),
        ("TMUX", "/tmp/tmux-0/default,1,0"),
        ("TMUX_PANE", "%1"),
        ("SECONDARY_GUARD_TIMEOUT", "1"),
    ];
    let t0 = std::time::Instant::now();
    let out = bin(HOOKS, &[], &ask, &w, &env);
    let took = t0.elapsed();
    assert!(
        text(&out.stdout).contains(r#""permissionDecision":"deny""#)
            || text(&out.stdout).contains(r#""permissionDecision": "deny""#),
        "{}",
        text(&out.stdout)
    );
    assert_eq!(out.status.code(), Some(0));
    assert!(
        took < std::time::Duration::from_millis(1700),
        "took {took:?}; stderr {}",
        text(&out.stderr)
    );
    eprintln!("a_hung_tmux_lookup: wall {took:?}");
}

/// A PreToolUse payload the way Claude Code sends it: the tool and its input.
fn pre_tool_call(tool: &str, input: &Value) -> String {
    json!({"hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": input}).to_string()
}

/// The `permissionDecision` and its reason from a PreToolUse hook document.
fn decision(out: &Output) -> (String, String) {
    let doc: Value = serde_json::from_str(&text(&out.stdout)).unwrap_or(Value::Null);
    let h = &doc["hookSpecificOutput"];
    let get = |k: &str| h[k].as_str().unwrap_or_default().to_owned();
    (get("permissionDecision"), get("permissionDecisionReason"))
}

/// Why: #12286 (W2f) closes once the Architect's hook program, the route
/// the D4x ruling chose over a `tm hook --secondary-guard` switch, is shown
/// to deny what `tm hook --egress-guard` does not cover: an ops-class
/// `Agent` call (SU-21) and a `SendMessage` to a secondary user (SU-3).
/// What: runs `trusty-architect-hooks` with no verb, as the settings entry
/// does, over PreToolUse JSON on stdin (secondary user `zz`, session
/// `tm-a`). Live request: a `vercel-ops` Agent call is denied (SU-14, the
/// architect role's ops rule), a `research` Agent call is allowed, and a
/// `SendMessage` to `zz` is denied (SU-10). No live request: a `SendMessage`
/// to `zz` must be denied with SU-3, one to a stranger is allowed. The SU-21
/// and SU-3 rules live in the `--role pm` branch, which the router runs
/// after the `architect` role since #12286 (owner ruling D5d).
/// Each deny is the PreToolUse deny document with exit 0.
/// Test: this test.
// See #12286
#[test]
fn hook_program_denies_ops_agent_and_sendmessage_to_a_secondary_user() {
    let ops = pre_tool_call(
        "Agent",
        &json!({"subagent_type": "vercel-ops", "prompt": "x"}),
    );
    let research = pre_tool_call(
        "Agent",
        &json!({"subagent_type": "research", "prompt": "x"}),
    );
    let to_user = pre_tool_call("SendMessage", &json!({"to": "zz", "message": "hello"}));
    let to_stranger = pre_tool_call(
        "SendMessage",
        &json!({"to": "fx-other", "message": "hello"}),
    );
    let (_live, w) = world(true);

    let out = bin(HOOKS, &[], &ops, &w, &[]);
    let (verdict, reason) = decision(&out);
    assert_eq!(
        out.status.code(),
        Some(0),
        "ops agent: {}",
        text(&out.stderr)
    );
    assert_eq!(verdict, "deny", "ops agent: {}", text(&out.stdout));
    assert!(
        reason.contains("SU-14 ops is excluded always"),
        "ops agent: {reason}"
    );

    let out = bin(HOOKS, &[], &research, &w, &[]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        decision(&out).0,
        "",
        "control, research agent: {}",
        text(&out.stdout)
    );

    let out = bin(HOOKS, &[], &to_user, &w, &[]);
    let (verdict, reason) = decision(&out);
    assert_eq!(
        out.status.code(),
        Some(0),
        "live send: {}",
        text(&out.stderr)
    );
    assert_eq!(verdict, "deny", "live send to zz: {}", text(&out.stdout));
    assert!(reason.contains("SU-10"), "live send to zz: {reason}");

    let (_idle, w) = world(false);
    let out = bin(HOOKS, &[], &to_stranger, &w, &[]);
    assert_eq!(
        decision(&out).0,
        "",
        "control, stranger: {}",
        text(&out.stdout)
    );

    let out = bin(HOOKS, &[], &to_user, &w, &[]);
    let (verdict, reason) = decision(&out);
    assert_eq!(
        out.status.code(),
        Some(0),
        "idle send: {}",
        text(&out.stderr)
    );
    assert_eq!(
        verdict,
        "deny",
        "SU-3: SendMessage to a registered secondary user with no live request is allowed \
         by the routed hook (decide_pm runs only for --role pm; route.rs run_guard passes \
         --role architect); stdout {:?}",
        text(&out.stdout)
    );
    assert!(reason.contains("SU-3"), "idle send to zz: {reason}");
}

/// Why: #12286 (D5d) keeps the guard fail-closed when the router runs the
/// `pm` role: its rules apply with no live request, so a call too malformed
/// to judge must be denied then too, not allowed.
/// What: no live request; a routed PreToolUse whose `tool_input` is not an
/// object is denied with the SU-20 malformed-call reason, exit 0. The
/// standalone `pre-tool --role architect` entry still allows it (its Dc6
/// short-circuit is unchanged).
/// Test: this test.
// See #12286
#[test]
fn the_routed_hook_denies_a_malformed_call_with_no_live_request() {
    let bad = json!({"hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": "x"})
        .to_string();
    let (routed, named) = both(false, &bad, &PRE, &[]);
    let (verdict, reason) = decision(&routed);
    assert_eq!(routed.status.code(), Some(0), "{}", text(&routed.stderr));
    assert_eq!(verdict, "deny", "malformed, idle: {}", text(&routed.stdout));
    assert!(reason.contains("SU-20 malformed hook call"), "{reason}");
    assert_eq!(
        (text(&named.stdout), named.status.code()),
        (String::new(), Some(0))
    );
}

/// A `fakebin` in `w` whose `tmux` exits 1, and a PATH that finds it first,
/// so the guard's session lookup (`TMUX_PANE` then tmux) fails.
fn failing_tmux_path(w: &Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    let fake = w.join("fakebin");
    std::fs::create_dir_all(&fake).expect("mkdir");
    let tmux = fake.join("tmux");
    std::fs::write(&tmux, "#!/bin/sh\nexit 1\n").expect("write");
    std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    format!(
        "{}:{}",
        fake.display(),
        std::env::var("PATH").unwrap_or_default()
    )
}

/// The Architect's replies to live requester `zz` on its own channel `sp`.
fn replies() -> [String; 2] {
    [
        pre_tool_call(
            "mcp__slack-mcp__slack_send_message",
            &json!({"channel_id": "sp", "text": "done"}),
        ),
        pre_tool_call(
            "mcp__gchat-mcp__gchat_answer",
            &json!({"space": "sp", "text": "done"}),
        ),
    ]
}

/// Why: #12286 Architect requirement: running the `pm` role in the routed
/// hook must not refuse the Architect's own reply to a secondary user when
/// that role's session lookup fails or names another session.
/// What: a live request from `zz`; a Slack and a Google Chat reply to the
/// requester's channel `sp` are allowed (empty stdout, exit 0) when the
/// lookup fails (no session variable, `TMUX_PANE` set, tmux exits 1) and
/// when it names a PM session (`SECONDARY_GUARD_SESSION=tm-proj-01`). The
/// `architect` role's SU-19 allow decides; the `pm` role does not run.
/// Test: this test.
// See #12286
#[test]
fn the_architect_reply_stays_allowed_when_the_session_lookup_fails() {
    let (_live, w) = world(true);
    let path = failing_tmux_path(&w);
    let failed = [
        ("PATH", path.as_str()),
        ("TMUX", "/tmp/tmux-0/default,1,0"),
        ("TMUX_PANE", "%1"),
    ];
    let pm = [("SECONDARY_GUARD_SESSION", "tm-proj-01")];
    for (variant, env) in [("lookup fails", &failed[..]), ("pm session", &pm[..])] {
        for reply in replies() {
            let out = bin(HOOKS, &[], &reply, &w, env);
            assert_eq!(
                out.status.code(),
                Some(0),
                "{variant}: {}",
                text(&out.stderr)
            );
            assert_eq!(
                text(&out.stdout),
                "",
                "{variant}: the Architect's reply {reply} was refused"
            );
        }
    }
}

/// Why: #12286 Fail-Open Check for the reply allow: it must come from the
/// live request, never from a failed session lookup.
/// What: no live request and a failing lookup (as above); the same replies
/// and a `SendMessage` to `zz` are each denied with SU-3, exit 0.
/// Test: this test.
// See #12286
#[test]
fn a_failed_session_lookup_with_no_live_request_still_denies_su3() {
    let (_idle, w) = world(false);
    let path = failing_tmux_path(&w);
    let env = [
        ("PATH", path.as_str()),
        ("TMUX", "/tmp/tmux-0/default,1,0"),
        ("TMUX_PANE", "%1"),
    ];
    let send = pre_tool_call("SendMessage", &json!({"to": "zz", "message": "hello"}));
    let [slack, gchat] = replies();
    for call in [slack, gchat, send] {
        let out = bin(HOOKS, &[], &call, &w, &env);
        let (verdict, reason) = decision(&out);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        assert_eq!(verdict, "deny", "{call}: {}", text(&out.stdout));
        assert!(reason.contains("SU-3"), "{call}: {reason}");
    }
}

/// Why: #12286 critic MEDIUM: with no live request, a PM session that could
/// write `current.json` would forge one, and the `architect` role would then
/// allow a channel reply that SU-3 denies.
/// What: no live request, no session name; Write, Edit, MultiEdit and
/// NotebookEdit on the users directory's `current.json`, by its full path
/// and by a `local/users/current.json` suffix, are each denied with the
/// SU-8 request-file reason, exit 0, and no `current.json` appears.
/// Test: this test.
// See #12286
#[test]
fn a_pm_session_cannot_forge_a_live_request() {
    let (_idle, w) = world(false);
    let exact = w.join("local/users/current.json");
    let paths = [
        exact.to_string_lossy().into_owned(),
        "/elsewhere/local/users/current.json".to_owned(),
    ];
    for tool in ["Write", "Edit", "MultiEdit", "NotebookEdit"] {
        for path in &paths {
            let call = pre_tool_call(tool, &json!({"file_path": path, "content": "{}"}));
            let out = bin(HOOKS, &[], &call, &w, &[]);
            let (verdict, reason) = decision(&out);
            assert_eq!(
                out.status.code(),
                Some(0),
                "{tool} {path}: {}",
                text(&out.stderr)
            );
            assert_eq!(verdict, "deny", "{tool} {path}: {}", text(&out.stdout));
            assert!(
                reason.contains("SU-8 request file writes are"),
                "{tool} {path}: {reason}"
            );
        }
    }
    assert!(!exact.exists(), "the hook created current.json");
}

/// Why: a session that can write `pending.json` can forge a request with any
/// user's grants, or drop one that waits.
/// What: Write, Edit, MultiEdit and NotebookEdit on the users directory's
/// `pending.json`, by its full path and by a `local/users/pending.json` suffix,
/// are each denied with the SU-8 staged-request reason. NotebookEdit names its
/// file `notebook_path`.
/// Test: this test.
// See #13886
#[test]
fn a_pm_session_cannot_write_the_staged_request() {
    let (_idle, w) = world(false);
    let exact = w.join("local/users/pending.json");
    let paths = [
        exact.to_string_lossy().into_owned(),
        "/elsewhere/local/users/pending.json".to_owned(),
    ];
    for (tool, key) in [
        ("Write", "file_path"),
        ("Edit", "file_path"),
        ("MultiEdit", "file_path"),
        ("NotebookEdit", "notebook_path"),
    ] {
        for path in &paths {
            let call = pre_tool_call(tool, &json!({key: path, "content": "{}"}));
            let out = bin(HOOKS, &[], &call, &w, &[]);
            let shown = text(&out.stdout);
            assert!(
                shown.contains("SU-8 staged request writes are"),
                "{tool} {path}: {shown}"
            );
            assert_eq!(decision(&out).0, "deny", "{tool} {path}: {shown}");
        }
    }
}
