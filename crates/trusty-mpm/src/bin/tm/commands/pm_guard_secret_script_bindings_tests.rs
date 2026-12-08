//! #10567 phase 2, option C (Architect ruling df-D5y): a `-c`/`eval`
//! command word that is a variable refuses as a computed command under its
//! own policy, GP-056, even when the same command line set it to a literal.
//! No same-line literal is resolved.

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

/// `None` when `command` refuses under GP-056 `computed-command`, else what
/// the guard did instead (#10567 option C).
fn not_gp056(command: &str, cwd: &std::path::Path) -> Option<String> {
    match evaluate_script_body_secret_read_labelled(command, cwd) {
        Some((COMPUTED_COMMAND_RULE, _)) => None,
        other => Some(format!("`{command}` gave {other:?}")),
    }
}

/// Assert every row refuses under GP-056, listing each row that did not.
fn assert_all_gp056<'a>(rows: impl IntoIterator<Item = &'a str>, cwd: &std::path::Path) {
    let open: Vec<String> = rows.into_iter().filter_map(|c| not_gp056(c, cwd)).collect();
    assert!(
        open.is_empty(),
        "rows not refused under GP-056:\n{}",
        open.join("\n")
    );
}

/// 🔴 REGRESSION (#10567 option C): the same-line shapes the real callers use
/// are not resolved; each command word stays computed and refuses under
/// GP-056.
#[test]
fn a_same_line_literal_command_word_refuses_10567() {
    let dir = dir();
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
        ("S=/opt/t; sh -c \"$S/run\" > /tmp/g/log 2>&1", "/opt/t/run"),
        // #10567: a braced use may be followed by any character.
        ("S=/opt/t; sh -c \"${S}.d/run\"", "/opt/t.d/run"),
        ("A=/a S=/opt/t; sh -c \"$S/run\"", "/opt/t/run"),
    ];
    for (command, literal) in rows {
        assert_eq!(
            script_units(command).err(),
            Some(ParseFailure::ComputedCommand),
            "{command} must not resolve to {literal}"
        );
    }
    assert_all_gp056(rows.iter().map(|(c, _)| *c), dir.path());
}

/// 🔴 REGRESSION (#10567 option C): a same-line literal naming a clean
/// script is not resolved, so the call refuses under GP-056 (fail closed).
#[test]
fn a_same_line_literal_clean_script_refuses_10567() {
    let dir = dir();
    let rows = [
        "S=.; nohup sh -c \"$S/x.sh --tag x $S/remote cargo test -p trusty-mpm\" &",
        "S=. && bash -c \"$S/x.sh\"",
        "S='.'; sh -c \"$S/x.sh\"",
        "S=.; sh -c \"${S}/x.sh\"",
        "S=.; eval \"$S/x.sh\"",
    ];
    assert_all_gp056(rows, dir.path());
}

/// 🔴 REGRESSION (#10567 option C): a same-line literal naming a
/// credential-reading script is not resolved either; it refuses as a
/// computed command (GP-056), naming the word as written.
#[test]
fn a_same_line_literal_credential_read_refuses_as_computed_10567() {
    let dir = dir();
    let rows = [
        "S=./steal.sh; sh -c \"$S\"",
        "S=. && bash -c \"$S/steal.sh\"",
    ];
    assert_all_gp056(rows, dir.path());
    for command in rows {
        let why = evaluate_script_body_secret_read(command, dir.path()).unwrap_or_default();
        assert!(why.contains("#10567"), "{command}: {why}");
        assert!(why.contains("`$S"), "{command}: {why}");
    }
}

/// 🔴 REGRESSION (#10567 phase 2, bypass table): each shape refuses as a
/// computed command under GP-056.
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
    }
    assert_all_gp056(rows, dir.path());
}

/// 🔴 REGRESSION (#10567 phase 2, code-critic round 1): shapes where zsh or
/// bash may use another value than the literal, or a statement it cannot see
/// runs between the binding and the use. Each refuses as a computed command
/// under GP-056; the failure message lists each row that did not refuse with
/// what it parsed to.
#[test]
fn a_value_the_shell_may_change_still_refuses_10567() {
    let dir = dir();
    let rows = [
        // F1: an unbraced use whose next character zsh reads as a subscript
        // or modifier (`"$S[1]x"` is `/x`, `"$S:h"` is `/`).
        "S=/ok; sh -c \"$S[1]x\"",
        "S=/ok; sh -c \"$S:h/x\"",
        "S=/ok; sh -c \"$S(x)\"",
        "S=/ok; sh -c \"$S.x\"",
        "S=/ok; sh -c \"$S-x\"",
        "S=/ok; sh -c \"$S#x\"",
        "S=/ok; sh -c \"$S%x\"",
        "S=/ok; sh -c \"$S=x\"",
        // F2: subscript arithmetic that assigns the name.
        "S=/ok; [ -v \"a[S=1]\" ]; sh -c \"$S/x\"",
        "S=/ok; test -v \"a[S=1]\"; sh -c \"$S/x\"",
        "S=/ok; echo $a[S=1]; sh -c \"$S/x\"",
        "S=/ok X=$a[S=1]; sh -c \"$S/x\"",
        "S=/ok; X=$a[S=1]; sh -c \"$S/x\"",
        "S=/ok; env X=$a[S=1] sh -c \"$S/x\"",
        // F3: any command between may be a function from the shell snapshot.
        "S=/ok; somefn; sh -c \"$S/x\"",
        "S=/ok; true; sh -c \"$S/x\"",
        "S=/opt/t; mkdir -p /tmp/g && sh -c \"$S/run\" > /tmp/g/log 2>&1",
        // A function before the binding may give the name an attribute
        // (`typeset -gu S` turns `/ok` into `/OK`).
        "somefn; S=/ok; sh -c \"$S/x\"",
        "cd /tmp && S=/ok; sh -c \"$S/x\"",
        // The command word must start with the use and hold no other one.
        "S=/ok; T=/b; sh -c \"$S$T/x\"",
        "S=/ok; sh -c \"/bin/$S\"",
    ];
    let open: Vec<String> = rows
        .iter()
        .filter_map(|command| {
            let parsed = script_units(command);
            let refused = parsed.as_ref().err() == Some(&ParseFailure::ComputedCommand)
                && not_gp056(command, dir.path()).is_none();
            (!refused).then(|| {
                let parsed = parsed.map(|u| u.into_iter().map(|u| u.argv).collect::<Vec<_>>());
                let verdict = evaluate_script_body_secret_read(command, dir.path());
                format!("`{command}` parsed {parsed:?}, verdict {verdict:?}")
            })
        })
        .collect();
    assert!(open.is_empty(), "rows not refused:\n{}", open.join("\n"));
}

/// 🔴 REGRESSION (#10567 option C): the 20 real same-line callers
/// (`df-T8w@1204` scan), rewritten with neutral paths. Each refuses under
/// GP-056 `computed-command`, not GP-007.
#[test]
fn the_real_same_line_callers_refuse_under_gp056_10567() {
    let dir = dir();
    // GATE stands for the gate string every gate caller passed.
    let gate = "$S/gate-log --tag t $S/evo cargo test > /tmp/w/t.log 2>&1; echo \\$? > /tmp/w/t.rc";
    let rows = [
        "C=$(grep -m1 '^ssh' notes.md) && bash -c \"$C\" 2>&1 | head -24",
        "grep -n x notes.md | head -6; G=\"env -u GH_TOKEN GH_CONFIG_DIR=$HOME/.config/gh gh api\"; eval \"$G repos/o/r/pulls/1/files\"",
        "D=\"python3 /opt/tools/datg.py --project /opt/p --session s\"; eval \"$D session set --help\" 2>&1 | head -40",
        "cd /tmp/w && S=/opt/tools; nohup bash -c \"GATE\" >/dev/null 2>&1 &",
        "W=/tmp/w; S=/opt/tools; cd $W; date +%s > /tmp/w/start; nohup sh -c \"GATE\" >/dev/null 2>&1 & echo $!",
        "cd /tmp/w && S=/opt/tools && (nohup sh -c \"GATE\" >/dev/null 2>&1 &) ; for i in $(seq 1 20); do test -f /tmp/w/t.rc && break; sleep 8; done",
        "cd /tmp/w && S=/opt/tools && (nohup sh -c \"GATE\" >/dev/null 2>&1 &) ; sleep 1",
        "cd /tmp/w && S=/opt/tools && (nohup sh -c \"GATE\" >/dev/null 2>&1 &) ; cat /tmp/w/t.rc",
        "cd /tmp/w && S=/tmp/copy.sh && scan=\"$(awk '/^# BEGIN/ {on=1}' \"$S\")\" && out=\"$(bash -c \"$scan\" 2>&1)\"; echo \"$out\"",
        "bad=\"$(printf '%s' x)\"; out=\"$(bash -c \"$bad\" 2>&1)\"; echo \"$out\"",
        "cd /tmp/w && S=/opt/tools && mkdir -p /tmp/a && (nohup sh -c \"GATE\" >/dev/null 2>&1 &) ; sleep 2; echo started",
        "cd /tmp/w && S=/opt/tools && (nohup sh -c \"GATE\" >/dev/null 2>&1 &) ; sleep 1; echo W=$?",
        "W=/tmp/w; S=/opt/tools; git -C $W checkout -q --detach abc123 && git -C $W rev-parse HEAD; mkdir -p /tmp/g; cd $W; nohup sh -c \"GATE\" > /dev/null 2>&1 &",
        "W=/tmp/w; S=/opt/tools; git -C $W status --short | head -3; cd $W; rm -f /tmp/g/a.log; nohup sh -c \"GATE\" > /dev/null 2>&1 &",
        "W=/tmp/w; S=/opt/tools; cd $W; rm -f /tmp/g/red.done; nohup sh -c \"GATE\" >/dev/null 2>&1 &",
        "W=/tmp/w; S=/opt/tools; cd $W; rm -f /tmp/g/a; G=\"$S/gate-log --tag t $S/evo\"; nohup sh -c \"$G cargo check -p c > /tmp/g/check.log 2>&1\" >/dev/null 2>&1 &",
        "cd /tmp/w && git ls-remote origin refs/pull/1/head && mkdir -p /tmp/g && S=/opt/tools && (nohup sh -c \"GATE\" >/dev/null 2>&1 & echo $!)",
        "cd /tmp/w && S=/opt/tools && (nohup sh -c \"GATE\" >/dev/null 2>&1 & echo $!)",
        "for c in \"bash scripts/check_a.sh\" \"cargo fmt --check\"; do eval \"$c\" 2>&1 | tail -8; done",
        "for s in 'echo a' 'echo b'; do /bin/bash -c \"$s\" 2>&1 | tr '\\n' ' '; echo; done",
    ];
    assert_eq!(rows.len(), 20);
    let commands: Vec<String> = rows.iter().map(|row| row.replace("GATE", gate)).collect();
    let parsed: Vec<&String> = commands
        .iter()
        .filter(|command| script_units(command).is_ok())
        .collect();
    assert!(parsed.is_empty(), "parsed: {parsed:#?}");
    assert_all_gp056(commands.iter().map(String::as_str), dir.path());
}
