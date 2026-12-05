//! #12610: the embedded rule that refuses local container and VM engines on
//! the Mac, and the `os` / `tool_input_unless_regex` predicates it uses.

use serde_json::{Value, json};

use super::eval::{Call, evaluate};
use super::{Action, OnError, RuleError, RuleSet, load};

const ID: &str = "no-local-container-engines";

/// The rule that denies `command` from Bash on `os`, if any.
fn denied(s: &RuleSet, command: &str, os: &str) -> Option<String> {
    let payload = json!({"hook_event_name": "PreToolUse", "tool_name": "Bash",
                         "tool_input": {"command": command, "description": "run it"}});
    let mut call = Call::new(&payload, super::Event::PreToolUse);
    call.os = os;
    let none = || None;
    evaluate(s, &call, &none).deny.map(|r| r.id.clone())
}

fn embedded() -> RuleSet {
    RuleSet::embedded().expect("embedded rules parse")
}

/// Why: #12610 AC1: on the Mac the hook refuses each local engine start and
/// `docker` / `kubectl` against a local context.
/// What: each AC1 command, `docker` / `kubectl` with no context flag, with
/// an explicit local context, and in a compound or prefixed command, is
/// denied by the rule on `macos`. #12610 fix round: an EVO route earlier in
/// the same command does not clear a local call, and the wrapper prefixes,
/// shell keywords, paths and app bundles the critic found are caught.
/// Test: this test.
#[test]
fn the_container_rule_refuses_local_engines_on_macos() {
    let s = embedded();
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
        // #12610 fix round: an EVO route does not clear a local call.
        "ssh evo-linux 'docker save app' | docker load",
        "docker --context evo save app | docker load",
        "docker --context evo ps; docker ps",
        "ssh evo-linux true && colima start",
        // #12610 fix round: prefixes and forms that hid the call.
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
/// What: the rule's message names `ssh evo-linux` and `docker --context evo`.
/// Test: this test.
#[test]
fn the_container_refusal_names_the_evo_routes() {
    let s = embedded();
    let rule = s.rules.iter().find(|r| r.id == ID).expect("container rule");
    assert_eq!(
        (rule.action, rule.on_error),
        (Action::Deny, OnError::FailOpen)
    );
    for route in ["ssh evo-linux", "docker --context evo"] {
        assert!(rule.message.contains(route), "{route}: {}", rule.message);
    }
}

/// Why: #12610 AC3: the EVO routes, and commands that only name an engine,
/// must pass, or the rule blocks the sanctioned path.
/// What: `docker --context evo`, `ssh evo-linux`, `DOCKER_CONTEXT=evo`, an
/// unrelated command and a command that only mentions `docker` or `kubectl`
/// as an argument are not denied on `macos`. Test: this test.
#[test]
fn evo_routes_and_unrelated_commands_pass() {
    let s = embedded();
    for cmd in [
        "docker --context evo ps",
        "docker --context=evo ps",
        "docker -c evo ps",
        "kubectl --context evo get pods",
        "ssh evo-linux 'docker ps'",
        r#"ssh evo-linux "cd /x && docker build .""#,
        r#"ssh evo-linux "cd x && docker compose up""#,
        "ssh -t evo-linux 'kind create cluster'",
        "DOCKER_CONTEXT=evo docker ps",
        "docker -H ssh://evo-linux ps",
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

/// Why: "this Mac" is decided by `std::env::consts::OS`; EVO (Linux) is
/// where container work belongs, and the same binary runs gates there.
/// What: on `linux` the rule denies none of the AC1 commands; another tool
/// than Bash is not matched either. Test: this test.
#[test]
fn the_container_rule_is_off_on_other_hosts() {
    let s = embedded();
    for cmd in ["docker ps", "rdctl start", "kind create cluster"] {
        assert_eq!(denied(&s, cmd, "linux"), None, "{cmd:?}");
    }
    let write = json!({"hook_event_name": "PreToolUse", "tool_name": "Write",
                       "tool_input": {"command": "docker ps"}});
    let mut call = Call::new(&write, super::Event::PreToolUse);
    call.os = "macos";
    assert!(evaluate(&s, &call, &|| None).deny.is_none());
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

/// Why: #12599 checklist, applied to #12610: an override must not turn the
/// container deny off by adding an exception or moving it to another host.
/// What: a same-id override that adds a catch-all `tool_input_unless_regex`,
/// sets `os` to `linux`, narrows the regex or turns the deny into context
/// keeps the embedded rule and warns naming the id; a reworded message
/// replaces it with no warning. Test: this test.
#[test]
fn an_override_cannot_weaken_the_container_deny() {
    let dir = tempfile::tempdir().expect("tmp");
    let cfg = dir.path().join("config");
    std::fs::create_dir_all(&cfg).expect("mkdir");
    let base = embedded();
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
    let rule = |when: Value, action: &str, message: &str| {
        json!({"id": ID, "event": "PreToolUse", "match": when, "action": action,
               "message": message, "on_error": "fail_open"})
    };
    let weak = [
        rule(with("tool_input_unless_regex", json!(".")), "deny", "m"),
        rule(with("os", json!("linux")), "deny", "m"),
        rule(with("tool_input_regex", json!("rdctl")), "deny", "m"),
        rule(original.clone(), "context", "m"),
    ];
    for r in weak {
        let doc = json!({"schema_version": 1, "rules": [r]});
        std::fs::write(cfg.join("hook-rules.json"), doc.to_string()).expect("write");
        let (s, warn) = load(Some(dir.path()));
        let warn = warn.unwrap_or_default();
        assert!(
            warn.contains("would weaken") && warn.contains(ID),
            "{warn:?}"
        );
        assert_eq!(denied(&s, "docker ps", "macos").as_deref(), Some(ID), "{r}");
    }
    let doc = json!({"schema_version": 1, "rules": [rule(original, "deny", "reworded")]});
    std::fs::write(cfg.join("hook-rules.json"), doc.to_string()).expect("write");
    let (s, warn) = load(Some(dir.path()));
    assert_eq!(warn, None);
    let r = s.rules.iter().find(|r| r.id == ID).expect("rule");
    assert_eq!(r.message, "reworded");
}
