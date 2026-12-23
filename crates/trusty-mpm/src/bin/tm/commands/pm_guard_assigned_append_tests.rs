//! A destination through a name whose first assignment is `NAME+=value`.

use super::tests::{
    Fixture, allowlist, architect_env, bound_env, fixture, payload, pm_env, scratch,
};
use super::*;
use serde_json::json;

fn bash(fx: &Fixture, command: &str) -> Option<String> {
    evaluate(
        &payload(fx, "Bash", json!({ "command": command })),
        &pm_env(fx),
        MpmConfig::default,
    )
}

/// Assert each command is refused under #12322 with a form that passes.
fn unresolved(fx: &Fixture, commands: &[&str]) {
    let t = scratch(fx);
    let mut allowed = Vec::new();
    for command in commands {
        let command = command.replace("@T", &t);
        match bash(fx, &command) {
            None => allowed.push(command),
            Some(reason) => assert!(reason.contains("rite denied"), "{command}: {reason}"),
        }
    }
    assert!(allowed.is_empty(), "allowed: {allowed:#?}");
}

/// A name whose first assignment appends holds its inherited value first, so
/// a write through it is refused.
#[test]
fn a_first_assignment_that_appends_is_refused_followup() {
    let fx = fixture();
    unresolved(
        &fx,
        &[
            "S+=@T/x; echo x > \"$S\"",
            "S+=/x; echo x > \"$S\"",
            "S+=.trusty-mpm/config.toml; echo x > \"$S\"", // path-literal: allow (guard input)
            "S+=$HOME/.trusty-mpm/config.toml; echo x > \"$S\"", // path-literal: allow (guard input)
            "export S+=@T/x; cp a.txt \"$S\"",
            "declare S+=@T/x; cp a.txt \"${S}\"",
            "S+=@T; S+=/x; echo x > \"$S\"",
            "S+=@T/x; S=@T/y; echo x > \"$S\"",
            "S+=@T/x; D=$S/y; echo x > \"$D\"",
            "bash -c 'S+=@T/x; echo x > \"$S\"'",
            "S+=/x; for S in @T/a; do ls; done; echo x > \"$S\"",
            "TMPDIR+=/x; echo x > \"$TMPDIR\"",
            "HOME+=/.trusty-mpm; echo x > \"$HOME/config.toml\"", // path-literal: allow (guard input)
            "PWD+=/../home/.trusty-mpm; echo x > \"$PWD/config.toml\"", // path-literal: allow (guard input)
        ],
    );
}

/// The refusal names the cause and how to write the command so it passes.
#[test]
fn the_append_refusal_shows_a_form_that_passes_followup() {
    let fx = fixture();
    let t = scratch(&fx);
    let reason = bash(&fx, &format!("S+={t}/x; echo x > \"$S\"")).expect("refused");
    assert!(reason.contains("#12322"), "{reason}");
    assert!(reason.contains("`S=`"), "{reason}");
    // The named form: an assignment before the append.
    assert_eq!(bash(&fx, &format!("S=; S+={t}/x; echo x > \"$S\"")), None);
}

/// An append after an assignment of the same text, or of a `for` name, keeps
/// its verdict.
#[test]
fn an_append_after_an_assignment_stays_allowed_followup() {
    let fx = fixture();
    let t = scratch(&fx);
    for command in [
        "S=@T; S+=/x; echo x > \"$S\"",
        "S=@T\nS+=/x\necho x > \"$S\"",
        "S=@T; S+=/x; S+=/y; cp a.txt \"$S\"",
        "export S=@T; S+=/x; echo x > \"$S\"",
        "for S in @T/a @T/b; do S+=.md; echo x > \"$S\"; done",
        "bash -c 'S=@T; S+=/x; echo x > \"$S\"'",
        "S+=@T/x; echo \"$S\"",
        "OPTS+=\" -v\"; echo x > @T/notes.md",
    ] {
        let command = command.replace("@T", &t);
        assert_eq!(bash(&fx, &command), None, "refused: {command}");
    }
}

/// The Architect's main thread keeps its verdict for an append to a `mktemp`
/// name, with and without a presence grant.
#[test]
fn the_architect_append_to_a_mktemp_name_keeps_its_verdict_followup() {
    let fx = fixture();
    let mut call = payload(
        &fx,
        "Bash",
        json!({ "command": "S=$(mktemp -d); S+=/x; echo x > \"$S\"" }),
    );
    call["cwd"] = json!(fx.project.display().to_string());
    for env in [bound_env(&fx), architect_env(&fx)] {
        assert_eq!(evaluate(&call, &env, || allowlist(&fx)), None);
    }
}
