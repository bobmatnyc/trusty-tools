//! #12599: `trusty-architect-hooks` with no verb routes the hook payload on
//! `hook_event_name` through the data rules.
//!
//! Each case runs the built binary in a synthetic checkout (an
//! `ARCHITECT.md` in a temp dir, a clean environment with no `$TMUX`), so
//! the session comes from the payload's `session_name`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_trusty-architect-hooks");

fn checkout() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tmp");
    let w = dir.path().canonicalize().expect("canonical");
    std::fs::write(w.join("ARCHITECT.md"), "synthetic\n").expect("marker");
    (dir, w)
}

fn bin(args: &[&str], stdin: &str, w: &Path) -> Output {
    let mut child = Command::new(BIN)
        .args(args)
        .current_dir(w)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", w)
        .env("ARCHITECT_OWNER_NAME", "Ann")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    {
        use std::io::Write as _;
        let mut pipe = child.stdin.take().expect("stdin");
        pipe.write_all(stdin.as_bytes()).expect("write stdin");
    }
    child.wait_with_output().expect("wait")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn ask(session: &str) -> String {
    json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "AskUserQuestion",
        "tool_input": {"questions": [{"question": "Ship it?"}]},
        "session_name": session,
    })
    .to_string()
}

fn decision(out: &Output) -> Option<(String, String)> {
    let v: Value = serde_json::from_slice(&out.stdout).ok()?;
    let h = &v["hookSpecificOutput"];
    Some((
        h["permissionDecision"].as_str()?.to_owned(),
        h["permissionDecisionReason"].as_str()?.to_owned(),
    ))
}

/// Why: AC1 and AC3 of #12599, and the regression: on origin/main a bare
/// `trusty-architect-hooks` printed the usage line and nothing on stdout.
/// What: AskUserQuestion from the main thread of tm-architect, piped to the
/// binary with no verb, prints the PreToolUse deny with the redirect text;
/// the same call from another session prints nothing. Exit is 0 both ways.
/// Test: this test.
#[test]
fn no_subcommand_stdin_routing_denies_ask_user_question() {
    let (_d, w) = checkout();
    let out = bin(&[], &ask("tm-architect"), &w);
    assert_eq!(out.status.code(), Some(0));
    let (verdict, reason) = decision(&out).unwrap_or_else(|| {
        panic!(
            "no PreToolUse decision; stdout {:?} stderr {:?}",
            text(&out.stdout),
            text(&out.stderr)
        )
    });
    assert_eq!(verdict, "deny");
    assert!(reason.contains("D item"), "{reason}");
    assert!(
        reason.contains("scripts/start-architect-questions.sh"),
        "{reason}"
    );
    let other = bin(&[], &ask("tm-trusty-tools"), &w);
    assert_eq!(
        (text(&other.stdout), other.status.code()),
        (String::new(), Some(0))
    );
}

/// Why: AC2 of #12599: a new deny needs no code change.
/// What: an override `config/hook-rules.json` with one Bash deny rule
/// (input pattern) denies a matching call and passes a different one; the
/// override merges with the embedded set by id, so the embedded AC3 deny
/// still refuses AskUserQuestion from tm-architect.
/// Test: this test.
#[test]
fn an_override_deny_rule_denies_with_no_code_change() {
    let (_d, w) = checkout();
    let rules = json!({"schema_version": 1, "rules": [{
        "id": "no-force-push",
        "event": "PreToolUse",
        "match": {"tool": "Bash", "tool_input_regex": r"git push\s+(-f|--force)", "caller": "any"},
        "action": "deny",
        "message": "force-push is refused",
        "on_error": "fail_open"
    }]});
    std::fs::create_dir_all(w.join("config")).expect("mkdir");
    std::fs::write(w.join("config/hook-rules.json"), rules.to_string()).expect("write");
    let call = |cmd: &str| {
        json!({"hook_event_name": "PreToolUse", "tool_name": "Bash",
               "tool_input": {"command": cmd}})
        .to_string()
    };
    let out = bin(&[], &call("git push --force origin x"), &w);
    assert_eq!(
        decision(&out),
        Some(("deny".to_owned(), "force-push is refused".to_owned()))
    );
    let out = bin(&[], &call("git push origin x"), &w);
    assert_eq!(text(&out.stdout), "");
    let out = bin(&[], &ask("tm-architect"), &w);
    let (verdict, reason) = decision(&out).expect("embedded AC3 deny");
    assert_eq!(verdict, "deny");
    assert!(reason.contains("D item"), "{reason}");
}

/// Why: #12610 end to end: the container rule, installed as an override,
/// refuses a local `docker` on the Mac and leaves the remote route alone.
/// What: with `tests/fixtures/container_rule.json` as the override, on
/// macOS `docker ps` prints a deny naming the ssh and docker-context routes;
/// on any other host it prints nothing. The remote route and `git status`
/// print nothing everywhere. Test: this test.
#[test]
fn the_binary_refuses_local_docker_only_on_the_mac() {
    let (_d, w) = checkout();
    std::fs::create_dir_all(w.join("config")).expect("mkdir");
    std::fs::write(
        w.join("config/hook-rules.json"),
        include_str!("fixtures/container_rule.json"),
    )
    .expect("write");
    let call = |cmd: &str| {
        json!({"hook_event_name": "PreToolUse", "tool_name": "Bash",
               "tool_input": {"command": cmd}})
        .to_string()
    };
    let out = bin(&[], &call("docker ps"), &w);
    if std::env::consts::OS == "macos" {
        let (verdict, reason) = decision(&out).expect("container deny");
        assert_eq!(verdict, "deny");
        for route in ["ssh buildhost", "docker --context remote-builder"] {
            assert!(reason.contains(route), "{route}: {reason}");
        }
    } else {
        assert_eq!(text(&out.stdout), "");
    }
    for cmd in ["docker --context remote-builder ps", "git status"] {
        let out = bin(&[], &call(cmd), &w);
        assert_eq!(text(&out.stdout), "", "{cmd}");
    }
}

/// Why: AC3 semantics of #12599: a bad rule file is skipped (fail open)
/// and says so, without dropping the embedded rules.
/// What: under a malformed override the embedded AC3 deny still refuses
/// AskUserQuestion from tm-architect; exit is 0 and stderr names the file.
/// Test: this test.
#[test]
fn a_malformed_override_keeps_the_embedded_deny_with_a_stderr_line() {
    let (_d, w) = checkout();
    std::fs::create_dir_all(w.join("config")).expect("mkdir");
    std::fs::write(w.join("config/hook-rules.json"), "{\"rules\": [").expect("write");
    let out = bin(&[], &ask("tm-architect"), &w);
    assert_eq!(out.status.code(), Some(0));
    let (verdict, reason) = decision(&out).expect("embedded AC3 deny");
    assert_eq!(verdict, "deny");
    assert!(reason.contains("D item"), "{reason}");
    let err = text(&out.stderr);
    assert!(
        err.contains("config/hook-rules.json") && err.contains("fail open"),
        "{err}"
    );
}

/// Why: AC1 of #12599: routed events run the built-ins through their
/// existing code paths. What: SessionStart (in tm-architect, the session
/// its rule names) and PostToolUse piped with no verb print what
/// `ilio-start` and `pending-hook-dedupe` print for the same input; a
/// payload with no routed event prints nothing and exits 0.
/// Test: this test.
#[test]
fn routed_events_print_what_their_verbs_print() {
    let cases = [
        (
            "ilio-start",
            // #12599 PR 4: the ilio-start rule runs in tm-architect only.
            json!({"hook_event_name": "SessionStart", "source": "startup", "session_name": "tm-architect"}),
        ),
        (
            "pending-hook-dedupe",
            json!({"hook_event_name": "PostToolUse", "tool_name": "Read"}),
        ),
    ];
    for (verb, payload) in cases {
        let payload = payload.to_string();
        let (_d1, a) = checkout();
        let (_d2, b) = checkout();
        let routed = bin(&[], &payload, &a);
        let named = bin(&[verb], &payload, &b);
        let strip = |o: &Output, w: &Path| {
            text(&o.stdout).replace(&w.to_string_lossy().into_owned(), "<W>")
        };
        assert_eq!(strip(&routed, &a), strip(&named, &b), "{verb}");
        assert_eq!(routed.status.code(), Some(0));
    }
    let (_d, w) = checkout();
    let out = bin(&[], "{\"hook_event_name\": \"Notification\"}", &w);
    assert_eq!(
        (text(&out.stdout), out.status.code()),
        (String::new(), Some(0))
    );
    assert!(text(&out.stderr).contains("no routed hook_event_name"));
}
