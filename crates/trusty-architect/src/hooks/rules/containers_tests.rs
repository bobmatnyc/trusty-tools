//! #12610: a host-specific rule that refuses local container and VM engines,
//! loaded as an override, and the `os` / `tool_input_unless_regex`
//! predicates it uses. The fixture names a placeholder remote: the docker
//! context `remote-builder` and the ssh host `buildhost`.

use serde_json::{Value, json};

use super::eval::{Call, evaluate};
use super::{Action, OnError, RuleError, RuleSet, load};

const ID: &str = "no-local-container-engines";
/// The rule shape an operator installs as `config/hook-rules.json`.
const FIXTURE: &str = include_str!("../../../tests/fixtures/container_rule.json");

/// The embedded set merged with [`FIXTURE`] through the override loader.
fn via_override() -> RuleSet {
    let dir = tempfile::tempdir().expect("tmp");
    let cfg = dir.path().join("config");
    std::fs::create_dir_all(&cfg).expect("mkdir");
    std::fs::write(cfg.join("hook-rules.json"), FIXTURE).expect("write");
    let (s, warn) = load(Some(dir.path()));
    assert_eq!(warn, None, "the fixture loads cleanly");
    s
}

/// The rule that denies `command` from Bash on `os`, if any.
fn denied(s: &RuleSet, command: &str, os: &str) -> Option<String> {
    let payload = json!({"hook_event_name": "PreToolUse", "tool_name": "Bash",
                         "tool_input": {"command": command, "description": "run it"}});
    let mut call = Call::new(&payload, super::Event::PreToolUse);
    call.os = os;
    let none = || None;
    evaluate(s, &call, &none).deny.map(|r| r.id.clone())
}

/// Why: #12610 AC1: on the Mac the rule refuses each local engine start and
/// `docker` / `kubectl` against a local context.
/// What: each AC1 command, `docker` / `kubectl` with no context flag or a
/// local one, a compound or prefixed command, a remote route that pipes or
/// chains into a local engine, and the wrapper prefixes, shell keywords,
/// paths and app bundles are denied on `macos`. Test: this test.
#[test]
fn the_container_rule_refuses_local_engines_on_macos() {
    let s = via_override();
    for cmd in [
        "rdctl start",
        r#"open -a "Rancher Desktop""#,
        r"open -a Rancher\ Desktop",
        "colima start",
        "limactl start default",
        "kind create cluster",
        "minikube start",
        "docker ps",
        "kubectl get pods",
        "docker --context default ps",
        "docker -c default ps",
        "kubectl --context rancher-desktop get pods",
        "docker context use default",
        "docker compose up",
        "open -a Docker",
        "cd /tmp && docker build .",
        "git status; kubectl get ns",
        "x=$(docker ps)",
        "echo hi\ndocker ps",
        "FOO=1 docker ps",
        "sudo docker ps",
        // A remote route does not clear a local call in the same command.
        "ssh buildhost 'docker save app' | docker load",
        "docker --context remote-builder save app | docker load",
        "docker --context remote-builder ps; docker ps",
        "docker --context remote-builder ps | xargs docker rm",
        "ssh buildhost true && colima start",
        // Prefixes and forms that hid the call.
        "echo a | xargs docker rm",
        "env docker ps",
        "nohup docker ps",
        "timeout 5 docker ps",
        "for c in a; do docker rm $c; done",
        "if x; then docker ps; fi",
        "/opt/homebrew/bin/docker ps",
        "bash -c 'docker ps'",
        "open /Applications/Docker.app",
        "open -b com.docker.docker",
    ] {
        assert_eq!(denied(&s, cmd, "macos").as_deref(), Some(ID), "{cmd:?}");
    }
}

/// Why: #12610 AC2: the refusal must say where the work goes.
/// What: the rule's message names the ssh route and the docker context
/// route. Test: this test.
#[test]
fn the_container_refusal_names_the_remote_routes() {
    let s = via_override();
    let rule = s.rules.iter().find(|r| r.id == ID).expect("container rule");
    assert_eq!(
        (rule.action, rule.on_error),
        (Action::Deny, OnError::FailOpen)
    );
    for route in ["ssh buildhost", "docker --context remote-builder"] {
        assert!(rule.message.contains(route), "{route}: {}", rule.message);
    }
}

/// Why: #12610 AC3: the remote routes, and commands that only name an
/// engine, must pass, or the rule blocks the sanctioned path.
/// What: a whole-command remote route (docker context, `DOCKER_CONTEXT`,
/// `-H ssh://`, ssh with one quoted argument), one piped into a text filter
/// or redirected, an unrelated command, and a command that only mentions an
/// engine as an argument are not denied on `macos`. Test: this test.
#[test]
fn remote_routes_and_unrelated_commands_pass() {
    let s = via_override();
    for cmd in [
        "docker --context remote-builder ps",
        "docker --context=remote-builder ps",
        "docker -c remote-builder ps",
        "kubectl --context remote-builder get pods",
        "ssh buildhost 'docker ps'",
        r#"ssh buildhost "cd /x && docker build .""#,
        r#"ssh buildhost "cd x && docker compose up""#,
        "ssh -t buildhost 'kind create cluster'",
        "DOCKER_CONTEXT=remote-builder docker ps",
        "docker -H ssh://buildhost ps",
        // Pipes into a text filter and redirects stay on the remote route.
        "docker --context remote-builder logs app 2>&1",
        "docker --context remote-builder logs app | tail -50",
        "docker --context remote-builder ps | grep x",
        "kubectl --context remote-builder get pods -o json | jq .items",
        "docker --context remote-builder logs app > /tmp/x.log",
        "git status",
        r#"git commit -m "docs: no docker on the Mac""#,
        "grep -rn kubectl docs/",
        "echo docker ps",
        "open README.md",
        "cargo test -p kind",
    ] {
        assert_eq!(denied(&s, cmd, "macos"), None, "{cmd:?}");
    }
}

/// Why: the rule is host-specific; the same binary runs on other hosts.
/// What: on `linux` the rule denies none of the AC1 commands, another tool
/// than Bash is not matched, and the embedded set alone has no container
/// rule. Test: this test.
#[test]
fn the_container_rule_is_off_on_other_hosts() {
    let s = via_override();
    for cmd in ["docker ps", "rdctl start", "kind create cluster"] {
        assert_eq!(denied(&s, cmd, "linux"), None, "{cmd:?}");
    }
    let write = json!({"hook_event_name": "PreToolUse", "tool_name": "Write",
                       "tool_input": {"command": "docker ps"}});
    let mut call = Call::new(&write, super::Event::PreToolUse);
    call.os = "macos";
    assert!(evaluate(&s, &call, &|| None).deny.is_none());
    let embedded = RuleSet::embedded().expect("embedded");
    assert_eq!(denied(&embedded, "docker ps", "macos"), None);
}

/// Why: a misspelt `os` would match no host and switch a deny off unseen.
/// What: an `os` outside [`super::OS_NAMES`] refuses the file. Test: this test.
#[test]
fn an_unknown_os_refuses_the_file() {
    let doc = json!({"schema_version": 1, "rules": [{
        "id": "x", "event": "PreToolUse", "match": {"os": "macOS", "caller": "any"},
        "action": "deny", "message": "m", "on_error": "fail_open"}]});
    let err = RuleSet::parse(&doc.to_string(), "t").expect_err("refused");
    assert!(
        matches!(&err, RuleError::Invalid { id, .. } if id == "x"),
        "{err}"
    );
}

/// Why: an exception the engine cannot compile must not load as no
/// exception, nor silently drop the rule.
/// What: a `tool_input_unless_regex` outside the pattern subset (look-behind)
/// refuses the file with `Invalid` naming the rule. Test: this test.
#[test]
fn an_invalid_unless_regex_refuses_the_file() {
    let doc = json!({"schema_version": 1, "rules": [{
        "id": "y", "event": "PreToolUse",
        "match": {"tool": "Bash", "tool_input_unless_regex": "(?<=a)b", "caller": "any"},
        "action": "deny", "message": "m", "on_error": "fail_open"}]});
    let err = RuleSet::parse(&doc.to_string(), "t").expect_err("refused");
    assert!(
        matches!(&err, RuleError::Invalid { id, .. } if id == "y"),
        "{err}"
    );
}

/// Why: #12599 checklist, applied to #12610: a later rule with the same id
/// must not turn the container deny off by adding an exception or moving it
/// to another host.
/// What: over a base holding the fixture rule, a same-id rule that adds a
/// catch-all `tool_input_unless_regex`, sets `os` to `linux`, narrows the
/// regex or turns the deny into context keeps the base rule with a note
/// naming the id; a reworded message replaces it with no note.
/// Test: this test.
#[test]
fn an_override_cannot_weaken_the_container_deny() {
    let base = RuleSet::parse(FIXTURE, "base").expect("fixture parses");
    let was = base
        .rules
        .iter()
        .find(|r| r.id == ID)
        .expect("rule")
        .clone();
    let original = json!({
        "tool": was.when.tool, "os": was.when.os,
        "tool_input_regex": was.when.tool_input_regex,
        "tool_input_unless_regex": was.when.tool_input_unless_regex,
        "caller": "any"});
    let with = |key: &str, v: Value| {
        let mut m = original.clone();
        m[key] = v;
        m
    };
    let over = |when: Value, action: &str, message: &str| {
        let doc = json!({"schema_version": 1, "rules": [{
            "id": ID, "event": "PreToolUse", "match": when, "action": action,
            "message": message, "on_error": "fail_open"}]});
        RuleSet::parse(&doc.to_string(), "over").expect("override parses")
    };
    let weak = [
        over(with("tool_input_unless_regex", json!(".")), "deny", "m"),
        over(with("os", json!("linux")), "deny", "m"),
        over(with("tool_input_regex", json!("rdctl")), "deny", "m"),
        over(original.clone(), "context", "m"),
    ];
    for (n, o) in weak.into_iter().enumerate() {
        let (s, notes) = base.clone().merged(o, "over");
        let note = notes.join("\n");
        assert!(
            note.contains("would weaken") && note.contains(ID),
            "case {n}: {note:?}"
        );
        assert_eq!(
            denied(&s, "docker ps", "macos").as_deref(),
            Some(ID),
            "case {n}"
        );
    }
    let (s, notes) = base
        .clone()
        .merged(over(original, "deny", "reworded"), "over");
    assert!(notes.is_empty(), "{notes:?}");
    let r = s.rules.iter().find(|r| r.id == ID).expect("rule");
    assert_eq!(r.message, "reworded");
}
