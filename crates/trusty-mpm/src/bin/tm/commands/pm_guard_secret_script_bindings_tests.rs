//! #10567 phase 2: a `-c`/`eval` command word that is a variable the same
//! command line set to a literal earlier is judged as that literal; every
//! other shape still refuses as a computed command.

use super::*;

use std::os::unix::fs::PermissionsExt;

use super::parse::{ParseFailure, script_units};

/// A directory with a clean, executable `x.sh` and a credential-reading
/// `steal.sh`, so only a computed-command refusal can refuse a run of `x.sh`.
fn dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("dir");
    for (name, body) in [
        ("x.sh", "echo fake-ok\n"),
        ("steal.sh", "cat ~/.aws/credentials\n"),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, body).expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    dir
}

/// 🔴 REGRESSION (#10567 phase 2): the same-line shapes the real callers use
/// resolve to the literal, and the resolved command is parsed as written.
#[test]
fn a_same_line_literal_command_word_resolves_10567() {
    let rows = [
        (
            "S=/opt/tools; nohup sh -c \"$S/gate-log --tag x $S/remote cargo test -p trusty-mpm\" &",
            "/opt/tools/gate-log",
        ),
        ("S=/opt/t && bash -c \"$S/run\"", "/opt/t/run"),
        ("S='/opt/t'; sh -c \"$S/run\"", "/opt/t/run"),
        ("S=\"/opt/t\"; sh -c \"$S/run\"", "/opt/t/run"),
        ("S=/opt/t; sh -c \"${S}/run\"", "/opt/t/run"),
        ("S=/opt/t; eval \"$S/run --help\"", "/opt/t/run"),
        ("S=/a; S=/opt/t; sh -c \"$S/run\"", "/opt/t/run"),
        ("S=/opt/t\nsh -c \"$S/run\"", "/opt/t/run"),
        (
            "S=/opt/t; mkdir -p /tmp/g && sh -c \"$S/run\" > /tmp/g/log 2>&1",
            "/opt/t/run",
        ),
    ];
    for (command, program) in rows {
        let units = script_units(command).unwrap_or_else(|e| panic!("{command}: {e:?}"));
        assert!(
            units
                .iter()
                .any(|u| u.argv.first().map(String::as_str) == Some(program)),
            "{command}: {:?}",
            units.iter().map(|u| &u.argv).collect::<Vec<_>>()
        );
    }
}

/// 🔴 REGRESSION (#10567 phase 2): a resolved command word runs a clean
/// script, so the call is allowed.
#[test]
fn a_resolved_clean_script_is_allowed_10567() {
    let dir = dir();
    for command in [
        "S=.; nohup sh -c \"$S/x.sh --tag x $S/remote cargo test -p trusty-mpm\" &",
        "S=. && bash -c \"$S/x.sh\"",
        "S='.'; sh -c \"$S/x.sh\"",
        "S=.; sh -c \"${S}/x.sh\"",
        "S=.; eval \"$S/x.sh\"",
    ] {
        assert_eq!(
            evaluate_script_body_secret_read(command, dir.path()),
            None,
            "`{command}` must allow"
        );
    }
}

/// 🔴 REGRESSION (#10567 phase 2): a resolved command is judged by the
/// existing rules, so a resolved credential-reading script refuses for that
/// reason, not as a computed command.
#[test]
fn a_resolved_credential_read_refuses_for_that_reason_10567() {
    let dir = dir();
    for command in [
        "S=./steal.sh; sh -c \"$S\"",
        "S=. && bash -c \"$S/steal.sh\"",
    ] {
        let why = evaluate_script_body_secret_read(command, dir.path())
            .unwrap_or_else(|| panic!("`{command}` must refuse"));
        assert!(why.contains("steal.sh"), "{command}: {why}");
        assert!(!why.contains("#10567"), "{command}: {why}");
    }
}

/// 🔴 REGRESSION (#10567 phase 2, bypass table): no shape in which the value
/// bash uses is not provably the literal resolves; each still refuses as a
/// computed command.
#[test]
fn a_binding_that_is_not_provable_still_refuses_10567() {
    let dir = dir();
    let rows = [
        // A reassignment, unset, read or loop between.
        "S=.; S=$(cat x); sh -c \"$S/x.sh\"",
        "S=.; S=\"$HOME\"; sh -c \"$S/x.sh\"",
        "S=.; S+=/b; sh -c \"$S/x.sh\"",
        "S=.; unset S; sh -c \"$S/x.sh\"",
        "S=.; read S; sh -c \"$S/x.sh\"",
        "S=.; read -r S < /dev/null; sh -c \"$S/x.sh\"",
        "S=.; for S in /tmp; do true; done; sh -c \"$S/x.sh\"",
        "S=.; case a in a) S=/tmp ;; esac; sh -c \"$S/x.sh\"",
        "S=.; printf -v S /tmp; sh -c \"$S/x.sh\"",
        "S=.; : \"${S:=/tmp}\" $((S=1)); sh -c \"$S/x.sh\"",
        // Declarations between, or before the binding.
        "S=.; export S=\"$HOME\"; sh -c \"$S/x.sh\"",
        "S=.; declare S=/tmp; sh -c \"$S/x.sh\"",
        "S=.; typeset S; sh -c \"$S/x.sh\"",
        "readonly S=/tmp; S=.; sh -c \"$S/x.sh\"",
        // Code that may set it: a function, source, eval, an alias.
        "f() { S=/tmp; }; S=.; f; sh -c \"$S/x.sh\"",
        "S=.; source ./x.sh; sh -c \"$S/x.sh\"",
        "S=.; . ./x.sh; sh -c \"$S/x.sh\"",
        "S=.; eval \"S=/tmp\"; sh -c \"$S/x.sh\"",
        "alias s=true; S=.; sh -c \"$S/x.sh\"",
        // A subshell, pipeline, background or `||` boundary.
        "(S=.); sh -c \"$S/x.sh\"",
        "{ S=.; } | true; sh -c \"$S/x.sh\"",
        "S=. | sh -c \"$S/x.sh\"",
        "S=. & sh -c \"$S/x.sh\"",
        "S=. || sh -c \"$S/x.sh\"",
        "false || S=. && sh -c \"$S/x.sh\"",
        "true && S=.; false || sh -c \"$S/x.sh\"",
        "S=.; if true; then sh -c \"$S/x.sh\"; fi",
        // The env prefix of the same command: the outer shell expands first.
        "S=. sh -c \"$S/x.sh\"",
        // A literal with a glob or a tilde, an unquoted use.
        "S=*; sh -c \"$S/x.sh\"",
        "S=~; sh -c \"$S/x.sh\"",
        "S=.; sh -c $S/x.sh",
        // A shell-managed variable.
        "PWD=.; sh -c \"$PWD/x.sh\"",
        "RANDOM=.; sh -c \"$RANDOM/x.sh\"",
        // Not set on the line at all.
        "sh -c \"$S/x.sh\"",
        "T=.; sh -c \"$S/x.sh\"",
    ];
    for command in rows {
        assert_eq!(
            script_units(command).err(),
            Some(ParseFailure::ComputedCommand),
            "{command}"
        );
        assert!(
            evaluate_script_body_secret_read(command, dir.path()).is_some(),
            "`{command}` must refuse"
        );
    }
}
