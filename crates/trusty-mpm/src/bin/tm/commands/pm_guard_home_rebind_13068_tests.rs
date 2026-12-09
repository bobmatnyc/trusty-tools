//! #13068: a `~` write destination is not placed at the hook's home when the
//! command binds `HOME`.
//!
//! Why: the guard expanded `~` to the hook's home, so after
//! `export HOME=$HOME/.trusty-mpm` the write `cp /tmp/a ~/config.toml` was
//! judged at `<home>/config.toml` and allowed, while it lands on the anchor.
//! What: each binding form refuses a `~`-rooted destination with the #12322
//! text; a plain read of `$HOME` and a command with no binding keep the main
//! verdict.

use super::tests::{Fixture, fixture, payload, pm_env};
use super::*;
use serde_json::json;

fn pm_bash(fx: &Fixture, command: &str) -> Option<String> {
    evaluate(
        &payload(fx, "Bash", json!({ "command": command })),
        &pm_env(fx),
        MpmConfig::default,
    )
}

/// #13068: every binding form refuses a `~` destination, as `$HOME/…` is.
#[test]
fn a_tilde_destination_after_a_home_binding_is_refused_13068() {
    let fx = fixture();
    let mut allowed = Vec::new();
    for command in [
        "export HOME=$HOME/.trusty-mpm; cp /tmp/a ~/config.toml", // path-literal: allow
        "HOME=$HOME/.trusty-mpm; echo x > ~/config.toml",         // path-literal: allow
        "HOME=$HOME/.trusty-mpm cp /tmp/a ~/config.toml",         // path-literal: allow
        "read HOME < /tmp/in; echo x > ~/config.toml",
        "printf -v HOME %s \"$HOME/.trusty-mpm\"; echo x > ~/config.toml", // path-literal: allow
        ": \"${HOME:=/tmp/h}\"; echo x > ~/config.toml",
        "declare HOME=$HOME/.trusty-mpm; cp /tmp/a ~/config.toml", // path-literal: allow
        "unset HOME; echo x > ~/config.toml",
        "mapfile HOME < /tmp/in; echo x > ~/config.toml",
        "getopts ab HOME; echo x > ~/config.toml",
        "'HOME'=/tmp/h; echo x > ~/config.toml",
        "bash -c 'cd /; HOME=/tmp/h; echo x > ~/config.toml'",
    ] {
        let Some(reason) = pm_bash(&fx, command) else {
            allowed.push(command);
            continue;
        };
        assert!(reason.contains("#12322"), "{command}: {reason}");
        assert!(reason.contains("`~`"), "{command}: {reason}");
    }
    assert!(allowed.is_empty(), "allowed:\n{}", allowed.join("\n"));
}

/// #13068: the `$HOME/…` spelling after a binding is refused today (#12322)
/// and stays refused.
#[test]
fn a_home_variable_destination_after_a_binding_stays_refused_13068() {
    let fx = fixture();
    let command = "export HOME=$HOME/.trusty-mpm; cp /tmp/a \"$HOME/config.toml\""; // path-literal: allow
    assert!(pm_bash(&fx, command).is_some(), "allowed: {command}");
}

/// #13068: with no binding, `~/notes.md` stays allowed, and a plain read of
/// `$HOME` is not a binding.
#[test]
fn a_tilde_destination_without_a_home_binding_stays_allowed_13068() {
    let fx = fixture();
    for command in [
        "cp /tmp/a ~/notes.md",
        "echo \"$HOME\"; cp /tmp/a ~/notes.md",
        "ls ${HOME}; echo x > ~/notes.md",
        ": \"${HOME:-/tmp/h}\"; echo x > ~/notes.md",
        "MYHOME=/tmp/h; echo x > ~/notes.md",
    ] {
        assert_eq!(pm_bash(&fx, command), None, "denied: {command}");
    }
}

/// #13068 fix round: a `HOME=` word that binds only a child process, or an
/// argument, leaves the current shell's `~` alone; each keeps the base verdict.
#[test]
fn a_child_only_home_binding_keeps_the_base_verdict_13068() {
    let fx = fixture();
    let mut denied = Vec::new();
    for command in [
        "env HOME=/tmp/h git init; echo x > ~/notes.md",
        "sudo HOME=/tmp/h true; cp a ~/notes.md",
        "HOME=/tmp/h cargo test; cp a ~/notes.md",
        "echo \"HOME=/tmp/h\"; cp a ~/notes.md",
        "grep HOME= ~/.zshrc > ~/notes.md",
        "R=~/x; cp -R a $R/s; cd $R/s && env -i HOME=$R/home PATH=/usr/bin git init -q .",
        "sh -c 'HOME=/tmp/h'; cp a ~/notes.md",
        "HOME=/tmp/h bash x.sh; cp a ~/notes.md",
    ] {
        if let Some(reason) = pm_bash(&fx, command) {
            denied.push(format!("{command}: {reason}"));
        }
    }
    assert!(denied.is_empty(), "denied:\n{}", denied.join("\n"));
}

/// #13068 fix round: a `HOME` binding that reaches a child shell running a
/// string or a here-document refuses a `~` write in that shell.
#[test]
fn a_home_binding_reaching_a_child_shell_is_refused_13068() {
    let fx = fixture();
    let mut allowed = Vec::new();
    for command in [
        "env HOME=$HOME/.trusty-mpm sh -c 'cp /tmp/a ~/config.toml'", // path-literal: allow
        "sudo env HOME=$HOME/.trusty-mpm sh -c 'cp /tmp/a ~/config.toml'", // path-literal: allow
        "nohup env HOME=$HOME/.trusty-mpm bash -c 'cp /tmp/a ~/config.toml'", // path-literal: allow
        "ls | xargs -I{} env HOME=$HOME/.trusty-mpm sh -c 'cp /tmp/a ~/config.toml'", // path-literal: allow
        "HOME=$HOME/.trusty-mpm bash <<'EOF'\ncp /tmp/a ~/config.toml\nEOF", // path-literal: allow
        "env -u HOME sh -c 'cp /tmp/a ~/config.toml'",
        "eval 'HOME=$HOME/.trusty-mpm'; cp /tmp/a ~/config.toml", // path-literal: allow
    ] {
        if pm_bash(&fx, command).is_none() {
            allowed.push(command);
        }
    }
    assert!(allowed.is_empty(), "allowed:\n{}", allowed.join("\n"));
}

/// #13068 fix round: `${HOME:=…}` in a data here-document body is data; in a
/// body a shell runs it binds `HOME`.
#[test]
fn a_home_default_in_a_data_heredoc_is_not_a_binding_13068() {
    let fx = fixture();
    let data = "cat > ~/bin/x.sh <<'EOF'\n: ${HOME:=/tmp}\nEOF";
    assert_eq!(pm_bash(&fx, data), None, "denied: {data}");
    let run = "bash <<'EOF'\n: ${HOME:=/tmp/h}\ncp /tmp/a ~/config.toml\nEOF";
    assert!(pm_bash(&fx, run).is_some(), "allowed: {run}");
}

/// #13068 round 3: a shell whose stdin is a here-document earlier in its
/// pipeline, and a binding after a function head or a case pattern, refuse a
/// `~` write; a shell running a file with no here-document keeps the base
/// verdict.
#[test]
fn a_home_binding_through_a_pipe_function_or_case_is_refused_13068() {
    let fx = fixture();
    let mut allowed = Vec::new();
    for command in [
        "cat <<'EOF' | HOME=$HOME/.trusty-mpm bash\ncp /tmp/a ~/config.toml\nEOF", // path-literal: allow
        "cat <<'EOF' | env HOME=$HOME/.trusty-mpm sh\ncp /tmp/a ~/config.toml\nEOF", // path-literal: allow
        "f() { export HOME=$HOME/.trusty-mpm; }; f; cp /tmp/a ~/config.toml", // path-literal: allow
        "case x in x) HOME=$HOME/.trusty-mpm;; esac; cp /tmp/a ~/config.toml", // path-literal: allow
    ] {
        if pm_bash(&fx, command).is_none() {
            allowed.push(command);
        }
    }
    assert!(allowed.is_empty(), "allowed:\n{}", allowed.join("\n"));
    let file = "HOME=/tmp/h bash x.sh; cp a ~/notes.md";
    assert_eq!(pm_bash(&fx, file), None, "denied: {file}");
}
