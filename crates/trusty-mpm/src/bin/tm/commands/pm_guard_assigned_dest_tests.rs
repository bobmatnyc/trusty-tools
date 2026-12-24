//! A write destination spelled through a variable the same command assigns
//! is judged at the path the variable resolves to.

use super::tests::{Fixture, fixture, payload, pm_env, scratch};
use super::*;
use crate::commands::pm_guard_secret_read::evaluate_secret_file_read_in;
use serde_json::json;

fn pm_bash(fx: &Fixture, command: &str) -> Option<String> {
    evaluate(
        &payload(fx, "Bash", json!({ "command": command })),
        &pm_env(fx),
        MpmConfig::default,
    )
}

fn secret_bash(command: &str) -> Option<String> {
    evaluate_secret_file_read_in("Bash", Some(&json!({ "command": command })), None)
}

// #13016: a `cd` target must not sit above the fixture, wherever TMPDIR is.
/// A plain directory under the fixture's tempdir, beside the test home, that
/// exists: a `cd` target no anchor sits under.
fn plain_dir(fx: &Fixture) -> String {
    let root = fx.home.parent().expect("fixture home has a parent");
    let dir = root.join("plain");
    std::fs::create_dir_all(&dir).expect("mkdir plain");
    dir.display().to_string()
}

/// A variable destination that resolves to a protected path is refused, in
/// each spelling: `"$S"`, `${S}`, `"$S"/x`, a copy, a here-document, a
/// reassignment and `export`.
#[test]
fn a_variable_destination_resolving_to_an_anchor_is_refused_t8m() {
    let fx = fixture();
    let home = fx.home.display().to_string();
    let launch = format!("{home}/.trusty-mpm/architect-launch"); // path-literal: allow (guard input)
    let config = format!("{home}/.trusty-mpm/config.toml"); // path-literal: allow (guard input)
    for command in [
        "S=$HOME/.trusty-mpm/config.toml; echo x > \"$S\"".to_owned(), // path-literal: allow (guard input)
        "S=$HOME/.trusty-mpm/config.toml; cp /tmp/a \"$S\"".to_owned(), // path-literal: allow (guard input)
        format!("S={launch}; cat > \"$S/rec.json\" <<'EOF'\n{{}}\nEOF"),
        "S=/tmp/ok; S=$HOME/.trusty-mpm/config.toml; echo x > \"$S\"".to_owned(), // path-literal: allow (guard input)
        "S=$HOME/.trusty-mpm/config.toml && echo x > ${S}".to_owned(), // path-literal: allow (guard input)
        format!("S={launch}; echo x > \"$S\"/x"),
        format!("export S={config}; echo x > \"$S\""),
        format!("S={config}\necho x > \"$S\""),
        "S=~/.trusty-mpm/config.toml; echo x >> \"$S\"".to_owned(), // path-literal: allow (guard input)
    ] {
        let reason = pm_bash(&fx, &command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(reason.contains("trust anchor"), "{command}: {reason}");
    }
}

/// A variable destination plus a literal suffix that spells a secret-bearing
/// name is refused, as the `Write` tool to that name is.
#[test]
fn a_variable_destination_resolving_to_a_secret_name_is_refused_t8m() {
    for command in [
        "S=/tmp/x/.en; cat > \"${S}v\" <<'EOF'\nhello\nEOF",
        "S=/tmp/x/.en; cat > \"${S}\"v <<'EOF'\nhello\nEOF",
        "S=/tmp/x/.en; cat > \"$S\"v <<'EOF'\nhello\nEOF",
        "S=/tmp/x/.en; cat > \"${S}v\".local <<'EOF'\nhello\nEOF",
        "S=/tmp/x/id_r; cat > \"${S}sa\" <<'EOF'\nhello\nEOF",
        "S=/tmp/x/.en; echo hello > \"${S}v\"",
        "S=/tmp/x/.en; cp /tmp/a \"${S}v\"",
    ] {
        let reason = secret_bash(command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(reason.contains("#7266"), "{command}: {reason}");
    }
}

/// An ordinary variable destination under a temp directory with an ordinary
/// name is allowed by both rules, as before.
#[test]
fn an_ordinary_variable_destination_stays_allowed_t8m() {
    let fx = fixture();
    let t = scratch(&fx);
    for command in [
        format!("S={t}/x; cat > \"$S/out.txt\" <<'EOF'\nhello\nEOF"),
        format!("T={t}/scan && cp a.txt \"$T/b.txt\""),
        format!("D={t}/w; mkdir -p \"$D\" && echo hi > \"${{D}}/log.txt\""),
        format!("bash -c 'D={t}/w; echo hi > \"$D/log.txt\"'"),
    ] {
        assert_eq!(
            pm_bash(&fx, &command),
            None,
            "anchor rule denied: {command}"
        );
        assert_eq!(secret_bash(&command), None, "secret rule denied: {command}");
    }
}

/// A bare `"$S"` destination that resolves to a secret-bearing name, with no
/// suffix, is refused.
#[test]
fn a_bare_variable_destination_resolving_to_a_secret_name_is_refused_t8m() {
    for command in [
        "S=/home/user/proj/.env; echo hello > \"$S\"",
        "S=/home/user/proj/.env.local; cp /tmp/a \"$S\"",
        "S=/home/user/.ssh/id_rsa; cat > \"$S\" <<'EOF'\nhello\nEOF",
    ] {
        let reason = secret_bash(command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(reason.contains("#7266"), "{command}: {reason}");
    }
}

/// A destination reached through a second assigned variable
/// (`A=<anchor dir>; S=$A/x`) is refused.
#[test]
fn an_indirect_variable_destination_resolving_to_an_anchor_is_refused_t8m() {
    let fx = fixture();
    let home = fx.home.display().to_string();
    let launch = format!("{home}/.trusty-mpm/architect-launch"); // path-literal: allow (guard input)
    for command in [
        format!("A={launch}; S=$A/x; echo y > \"$S\""),
        format!("A={launch}; S=${{A}}/x; echo y > \"$S\""),
        "A=$HOME/.trusty-mpm; S=$A/config.toml; echo y > \"$S\"".to_owned(), // path-literal: allow (guard input)
    ] {
        let reason = pm_bash(&fx, &command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(reason.contains("trust anchor"), "{command}: {reason}");
    }
}

/// An assignment and write inside a `bash -c` string are read as the outer
/// command's are.
#[test]
fn a_variable_destination_inside_a_shell_string_is_refused_t8m() {
    let fx = fixture();
    let home = fx.home.display().to_string();
    let launch = format!("{home}/.trusty-mpm/architect-launch"); // path-literal: allow (guard input)
    for command in [
        format!("bash -c 'S={launch}; echo x > \"$S\"'"),
        format!("sh -c 'S={launch}/rec.json && echo x > $S'"),
    ] {
        let reason = pm_bash(&fx, &command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(reason.contains("trust anchor"), "{command}: {reason}");
    }
    let command = "bash -c 'S=/home/user/proj/.en; echo hello > \"${S}v\"'";
    let reason = secret_bash(command).unwrap_or_else(|| panic!("allowed: {command}"));
    assert!(reason.contains("#7266"), "{command}: {reason}");
}

/// A command whose writes the guard cannot place, with an assigned variable
/// in it, is refused by the secret-name rule on its own, not left to the
/// trust-anchor rule.
#[test]
fn an_unplaceable_write_through_an_assigned_variable_is_refused_t8m() {
    for command in [
        "S=/home/user/proj/.en; echo /tmp/a | xargs -I{} cp {} \"${S}v\"",
        "S=/home/user/proj/.en; ls | xargs mv -t \"${S}v\"",
    ] {
        let reason = secret_bash(command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(reason.contains("#7266"), "{command}: {reason}");
    }
}

/// #12322: a PM write refused because its destination cannot be resolved.
fn unresolved(fx: &Fixture, command: &str) -> String {
    let reason = pm_bash(fx, command).unwrap_or_else(|| panic!("allowed: {command}"));
    assert!(reason.contains("#12322"), "{command}: {reason}");
    reason
}

/// #12322 (ruling A): a destination assigned from a command substitution is
/// refused, a `/tmp` prefix chosen by the command included.
#[test]
fn an_unreadable_command_substitution_destination_is_refused_12322() {
    let fx = fixture();
    for command in [
        "S=$(cat /home/user/p.txt); echo x > \"$S\"",
        "S=`cat /home/user/p.txt`; echo x > \"$S\"",
        "S=$(pwd)/out; cp a.txt \"$S\"",
        "S=/tmp/$(cat /home/user/p.txt); echo x > \"$S\"",
        "TMPFILE=$(cat /home/user/p.txt); echo x > \"$TMPFILE\"",
        "echo x > \"$(cat /home/user/p.txt)\"",
    ] {
        unresolved(&fx, command);
    }
}

/// #12322: a parameter-expansion destination is refused.
#[test]
fn an_unreadable_parameter_expansion_destination_is_refused_12322() {
    let fx = fixture();
    // The #8454 name rule already refuses these, with its own text.
    for command in [
        "echo x > \"${S:-/tmp/x}\"",
        "S=/tmp/x/y; echo x > \"${S%/*}/z\"",
        "S=${X:-/tmp/a}; echo x > \"$S\"",
    ] {
        assert!(pm_bash(&fx, command).is_some(), "allowed: {command}");
    }
    for command in ["echo x > \"${S:-out}\"", "echo x > \"${!S}\""] {
        unresolved(&fx, command);
    }
}

/// #12322: a destination set by `read`, or by another builtin that assigns
/// from input, is refused, even after a literal assignment.
#[test]
fn an_unreadable_read_destination_is_refused_12322() {
    let fx = fixture();
    for command in [
        "read S; echo x > \"$S\"",
        "read -r a S < /tmp/in; cp a.txt \"$S\"",
        "S=/tmp/ok; read S; echo x > \"$S\"",
        "printf -v S %s x; echo x > \"$S\"",
        "while read f; do echo x > \"$f\"; done < /tmp/list",
    ] {
        unresolved(&fx, command);
    }
}

/// #12322: a destination whose variable the command never assigns is
/// refused, and the text names the token and the forms that pass.
#[test]
fn an_unreadable_unassigned_destination_is_refused_12322() {
    let fx = fixture();
    for command in [
        "echo x > \"$OUT\"",
        "echo x > ${OUT}",
        "cat a.txt > \"$S/m/lib/out.sh\"",
        "cp a.txt $S/m/lib/",
        "cd /tmp/x && echo x > $f",
        "echo x > \"$1\"",
    ] {
        unresolved(&fx, command);
    }
    // The #8454 project-settings rule already refuses this one.
    let command = "ls | xargs cp -t \"$D\"";
    assert!(pm_bash(&fx, command).is_some(), "allowed: {command}");
    let reason = unresolved(&fx, "echo x > \"$OUT\"");
    assert!(reason.contains("`$OUT`"), "{reason}");
    assert!(reason.contains("literal absolute path"), "{reason}");
    assert!(reason.contains("`F=$(mktemp)`"), "{reason}");
}

/// #12322: a destination reached through more than 4 nested variables is
/// refused; 4 stay allowed.
#[test]
fn an_unreadable_deeply_nested_destination_is_refused_12322() {
    let fx = fixture();
    let t = scratch(&fx);
    // #13033: the round limit refuses it before the #12322 rule is asked.
    let five = format!("A={t}/a; B=$A; C=$B; D=$C; E=$D; echo x > \"$E/out.txt\"");
    let reason = pm_bash(&fx, &five).unwrap_or_else(|| panic!("allowed: {five}"));
    assert!(
        reason.contains("more values than the guard resolves"),
        "{reason}"
    );
    let four = format!("A={t}/a; B=$A; C=$B; D=$C; echo x > \"$D/out.txt\"");
    assert_eq!(pm_bash(&fx, &four), None, "denied: {four}");
}

/// #12750: a 4-deep destination through a regular file does not resolve, so
/// the #8878 rule refuses it whatever the host's `/tmp` holds.
#[test]
#[serial_test::parallel]
fn a_nested_destination_through_a_file_is_refused_12750() {
    let fx = fixture();
    let t = scratch(&fx);
    std::fs::create_dir_all(&t).expect("mkdir scratch");
    std::fs::write(format!("{t}/a"), "file\n").expect("write file a");
    let four = format!("A={t}/a; B=$A; C=$B; D=$C; echo x > \"$D/out.txt\"");
    let reason = pm_bash(&fx, &four).unwrap_or_else(|| panic!("allowed: {four}"));
    assert!(reason.contains("does not resolve"), "{reason}");
    assert!(reason.contains("a path through a file"), "{reason}");
}

/// #12322 (ruling A exception): a destination assigned only from `mktemp`
/// stays allowed, in each spelling.
#[test]
fn a_mktemp_destination_stays_allowed_12322() {
    let fx = fixture();
    for command in [
        "F=$(mktemp); echo x > \"$F\"",
        "F=`mktemp -d`; echo x > \"$F/out.txt\"",
        "F=\"$(mktemp -t scan.XXXXXX)\"; cp a.txt \"$F\"",
        "F=$(mktemp /tmp/scan.XXXXXX); echo x > $F",
        "D=$(mktemp -d -p /tmp); echo hi > \"$D/log.txt\"",
        "export F=$(mktemp --suffix=.txt); echo x > \"$F\"",
        "F=$(mktemp -q --tmpdir=/tmp scan.XXXXXX); echo x | tee \"$F\"",
    ] {
        assert_eq!(pm_bash(&fx, command), None, "denied: {command}");
    }
}

/// #12322: the `mktemp` exception ends on reassignment, and a `mktemp`
/// template or directory in a protected location is judged there.
#[test]
fn a_mktemp_destination_reassigned_or_in_an_anchor_dir_is_refused_12322() {
    let fx = fixture();
    for command in [
        "F=$(mktemp); F=/tmp/x; echo x > \"$F\"",
        "F=$(mktemp); F=$(cat /home/user/p.txt); echo x > \"$F\"",
        "F=$(mktemp); read F; echo x > \"$F\"",
        "F=$(mktemp --tmpdir=$HOME/.trusty-mpm); echo x > \"$F\"", // path-literal: allow (guard input)
    ] {
        unresolved(&fx, command);
    }
    for command in [
        "F=$(mktemp ~/.trusty-mpm/architect-launch/x.XXXXXX); echo x > \"$F\"", // path-literal: allow (guard input)
        "F=$(mktemp -p ~/.trusty-mpm/architect-launch); echo x > \"$F\"", // path-literal: allow (guard input)
        "F=$(mktemp ~/.trusty-mpm/cfg.XXXXXX); cp a.txt \"$F\"", // path-literal: allow (guard input)
    ] {
        let reason = pm_bash(&fx, command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(reason.contains("trust anchor"), "{command}: {reason}");
    }
}

/// #12322 fail-open check: a `mktemp` call or destination the guard cannot
/// parse is refused, never allowed.
#[test]
fn an_unparseable_mktemp_or_destination_is_refused_12322() {
    let fx = fixture();
    for command in [
        "F=$(mktemp --bogus); echo x > \"$F\"",
        "F=$(mktemp -p); echo x > \"$F\"",
        "F=$(mktemp a.XXXXXX b.XXXXXX); echo x > \"$F\"",
        "F=$(mktemp -t /tmp/a.XXXXXX); echo x > \"$F\"",
        "F=$(mktemp)/sub; echo x > \"$F\"",
        "F=$(mktemp; echo x > \"$F\"",
        "echo x > \"${S\"",
    ] {
        assert!(pm_bash(&fx, command).is_some(), "allowed: {command}");
    }
}

/// #12322: literal destinations and variables the guard reads (assigned
/// literally, or by a `for` loop over literal words) stay allowed.
#[test]
fn a_readable_or_loop_variable_destination_stays_allowed_12322() {
    let fx = fixture();
    let t = scratch(&fx);
    for command in [
        format!("echo x > {t}/out.txt"),
        "for f in a.txt b.txt; do echo x > \"$f\"; done".to_owned(),
        "for f in *.log; do sed -i '' s/a/b/ \"$f\"; done".to_owned(),
        format!("cd {t}/x && for f in a b; do sed -i '' s/a/b/ $f; done"),
        "f=out.tsv; echo x > $f".to_owned(),
        "echo x > $HOME/scratch/out.txt".to_owned(),
    ] {
        assert_eq!(pm_bash(&fx, &command), None, "denied: {command}");
    }
}

/// #12322 criterion 4: a copy into a literal non-anchor directory whose file
/// name is expanded and suffixed is allowed; into an anchor directory it is
/// still refused.
#[test]
fn a_copy_to_a_suffixed_variable_name_outside_every_anchor_is_allowed_12322() {
    let fx = fixture();
    let t = scratch(&fx);
    for command in [
        format!("cp a.txt {t}/ppscan/$f.json"),
        format!("cp a.txt {t}/leakscan/$f.out"),
        format!("for f in a b; do cp a.txt {t}/ppscan/$f.json; done"),
    ] {
        assert_eq!(pm_bash(&fx, &command), None, "denied: {command}");
    }
    let command = "cp a.txt ~/.trusty-mpm/architect-launch/$f.json"; // path-literal: allow (guard input)
    let reason = pm_bash(&fx, command).unwrap_or_else(|| panic!("allowed: {command}"));
    assert!(reason.contains("trust anchor"), "{command}: {reason}");
}

/// #12322 fix round (critic HIGH): a `mktemp` the command defines as a
/// function or alias is not the system `mktemp`, so its value is unreadable.
#[test]
fn a_mktemp_function_or_alias_destination_is_refused_12322() {
    let fx = fixture();
    for command in [
        "mktemp() { echo ~/.trusty-mpm/config.toml; }; F=$(mktemp); echo x > \"$F\"", // path-literal: allow (guard input)
        "mktemp () { echo /home/user/x; }; F=$(mktemp); echo x > \"$F\"",
        "function mktemp { echo /home/user/x; }; F=$(mktemp); echo x > \"$F\"",
        "alias mktemp='echo /home/user/x'; F=$(mktemp); echo x > \"$F\"",
        "bash -c 'mktemp() { echo /home/user/x; }; F=$(mktemp); echo x > \"$F\"'",
        "eval 'mktemp() { echo /home/user/x; }'; F=$(mktemp); echo x > \"$F\"",
    ] {
        unresolved(&fx, command);
    }
}

/// #12322 fix round (critic HIGH): a default `mktemp` after the command sets
/// `TMPDIR` lands there, and is judged there.
#[test]
fn a_mktemp_in_a_command_set_tmpdir_is_judged_there_12322() {
    let fx = fixture();
    for command in [
        "export TMPDIR=~/.trusty-mpm/architect-launch; F=$(mktemp); echo x > \"$F\"", // path-literal: allow (guard input)
        "TMPDIR=~/.trusty-mpm; F=$(mktemp -d); echo x > \"$F/out.txt\"", // path-literal: allow (guard input)
        "declare TMPDIR=$HOME/.trusty-mpm; F=$(mktemp -t scan.XXXXXX); cp a.txt \"$F\"", // path-literal: allow (guard input)
    ] {
        let reason = pm_bash(&fx, command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(reason.contains("trust anchor"), "{command}: {reason}");
    }
    for command in [
        "TMPDIR=$(cat /home/user/p.txt); F=$(mktemp); echo x > \"$F\"",
        "read TMPDIR; F=$(mktemp); echo x > \"$F\"",
    ] {
        unresolved(&fx, command);
    }
    let command = "export TMPDIR=/tmp/scratch; F=$(mktemp); echo x > \"$F\"";
    assert_eq!(pm_bash(&fx, command), None, "denied: {command}");
}

/// #12322 fix round (critic MEDIUM): `mktemp` inside a `bash -c` or `eval`
/// string, a substitution that runs more than `mktemp`, and a `mktemp` value
/// with a suffix after it, each with the verdict it gets.
#[test]
fn a_wrapped_or_composite_mktemp_destination_records_its_verdict_12322() {
    let fx = fixture();
    for command in [
        "bash -c 'F=$(mktemp); echo x > \"$F\"'",
        "eval 'F=$(mktemp); echo x > \"$F\"'",
    ] {
        assert_eq!(pm_bash(&fx, command), None, "denied: {command}");
    }
    for command in [
        "bash -c 'F=$(mktemp ~/.trusty-mpm/architect-launch/x.XXXXXX); echo x > \"$F\"'", // path-literal: allow (guard input)
        "eval 'F=$(mktemp -p ~/.trusty-mpm/architect-launch); echo x > \"$F\"'", // path-literal: allow (guard input)
    ] {
        let reason = pm_bash(&fx, command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(reason.contains("trust anchor"), "{command}: {reason}");
    }
    for command in [
        "F=$(mktemp; cat /home/user/p.txt); echo x > \"$F\"",
        "F=$(mktemp)$X; echo x > \"$F\"",
        "X=/x; F=$(mktemp)$X; echo x > \"$F\"",
    ] {
        unresolved(&fx, command);
    }
}

/// #12322 fix round 2 (critic HIGH): any `PATH` assignment may put another
/// `mktemp` first, so it ends the `mktemp` exception, in every spelling.
#[test]
fn a_path_change_ends_the_mktemp_exception_12322() {
    let fx = fixture();
    for command in [
        "PATH=/home/user/bin:$PATH; F=$(mktemp); echo x > \"$F\"",
        "export PATH=/home/user/bin:$PATH; F=$(mktemp); echo x > \"$F\"",
        "declare PATH=/home/user/bin; F=$(mktemp); echo x > \"$F\"",
        "typeset PATH=/home/user/bin; F=$(mktemp); echo x > \"$F\"",
        "env PATH=/home/user/bin true; F=$(mktemp); echo x > \"$F\"",
        "read PATH; F=$(mktemp); echo x > \"$F\"",
        "printf -v PATH %s /home/user/bin; F=$(mktemp); echo x > \"$F\"",
        "bash -c 'PATH=/home/user/bin; F=$(mktemp); echo x > \"$F\"'",
        "eval 'PATH=/home/user/bin'; F=$(mktemp); echo x > \"$F\"",
    ] {
        unresolved(&fx, command);
    }
    let command = "F=$(mktemp); echo x > \"$F\"";
    assert_eq!(pm_bash(&fx, command), None, "denied: {command}");
}

/// #13016: a PM write the guard allows.
fn allowed(fx: &Fixture, command: &str) {
    assert_eq!(pm_bash(fx, command), None, "denied: {command}");
}

/// #13016 (a): a `mktemp` assignment at the start of a line is recorded, so
/// a later write through it is no longer refused as unassigned.
#[test]
fn a_line_start_mktemp_after_a_cd_is_allowed_13016() {
    let fx = fixture();
    let c = plain_dir(&fx);
    allowed(&fx, &format!("cd {c}\nd=$(mktemp -d)\necho x > $d/out.txt"));
}

/// #13016 (a): the here-document form of the same command.
#[test]
fn a_line_start_mktemp_heredoc_form_is_allowed_13016() {
    let fx = fixture();
    let c = plain_dir(&fx);
    allowed(
        &fx,
        &format!("cd {c}\nD=$(mktemp -d)\ncat > $D/f.py <<'EOF'\nprint(1)\nEOF"),
    );
}

/// #13016 (a): the name rule still refuses a protected name, and a path the
/// guard cannot place, after a line-start `mktemp`; an unevaluated file name
/// keeps its #12322 refusal.
#[test]
fn a_line_start_mktemp_keeps_the_name_rule_13016() {
    let fx = fixture();
    let c = plain_dir(&fx);
    for command in [
        format!("cd {c}\nD=$(mktemp -d)\ncat > $D/config.toml <<'EOF'\nx\nEOF"),
        "S=$(mktemp -d)\necho x > $S/../a.txt".to_owned(),
    ] {
        let reason = pm_bash(&fx, &command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(
            reason.contains("matches a protected name in a directory the guard cannot place"),
            "{command}: {reason}"
        );
    }
    for command in [
        "S=$(mktemp -d)\necho x > $S/$n.json",
        "S=$(mktemp -d)\necho x > $S/$(basename $f)",
    ] {
        let reason = unresolved(&fx, command);
        assert!(reason.contains("does not evaluate"), "{command}: {reason}");
    }
}

/// #13016 (a) fail-open check: a line-start assignment the shell does not run
/// as a command records no name, so the write stays refused as unassigned.
/// Each row is a decoy the quote guard must skip.
#[test]
fn a_decoy_in_a_nested_quote_multiline_string_is_refused_13016() {
    let fx = fixture();
    unresolved(&fx, "echo \"a'b\" 'c\nd=$(mktemp)\ne'\necho x > $d/y");
}

/// #13016 (a): a `\"` inside a multi-line `".."` does not end it.
#[test]
fn a_decoy_after_an_escaped_quote_is_refused_13016() {
    let fx = fixture();
    unresolved(&fx, "echo \"a\\\"\nd=$(mktemp)\nb\"\necho x > $d/y");
}

/// #13016 (a): a `$'..'` string the quote scan misreads records no boundary.
#[test]
fn a_decoy_in_an_ansi_c_string_is_refused_13016() {
    let fx = fixture();
    unresolved(&fx, "echo $'a\\'\nd=$(mktemp)\nb' \\'\necho x > $d/y");
}

/// #13016 (a): a `\` continuation makes the next line an argument.
#[test]
fn a_decoy_on_a_continued_line_is_refused_13016() {
    let fx = fixture();
    unresolved(&fx, "echo x \\\nd=$(mktemp)\necho x > $d/y");
}

/// #13016 (a): unbalanced quotes record no newline boundary; an apostrophe in
/// a comment is the flip this costs. The second row is stopped by the
/// balance term alone: the comment's `'` shifts the scan, so the decoy's
/// newline reads as unquoted.
#[test]
fn an_unbalanced_text_records_no_newline_boundary_13016() {
    let fx = fixture();
    unresolved(&fx, "# it's\nd=$(mktemp)\necho x > $d/y");
    unresolved(&fx, "# it's\necho 'q\nd=$(mktemp)\n'\necho x > $d/y");
}

/// #13016 (a): a data here-document body is blanked before the scan.
#[test]
fn a_decoy_in_a_data_heredoc_body_is_refused_13016() {
    let fx = fixture();
    let t = scratch(&fx);
    unresolved(
        &fx,
        &format!("cat > {t}/b.txt <<'EOF'\nd=$(mktemp)\nEOF\necho x > $d/y"),
    );
}

/// #13016 residual R3 (accepted, see the PR body): a decoy the guard cannot
/// tell from a real line-start assignment. Pinned so a fix updates it.
/// #13020: R1, a decoy after the write, is refused by the order rule, and
/// R2, a decoy inside a quoted string, is not in command position.
#[test]
fn the_newline_decoy_shapes_are_a_documented_residual_13016() {
    let fx = fixture();
    unresolved(&fx, "echo x > $d/y; cat <<EOF\nd=$(mktemp)");
    unresolved(
        &fx,
        "echo \"x $(echo \"\nd=$(mktemp)\n\" )\"\necho x > $d/y",
    );
    allowed(&fx, "bash <<EOF\nd=$(mktemp)\nEOF\necho x > $d/y");
}

/// #13016 (e): a variable copy source is judged by its basename, so the
/// directories of its path no longer refuse the copy.
#[test]
fn a_variable_source_into_a_mktemp_dest_takes_its_basename_13016() {
    let fx = fixture();
    let home = fx.home.display().to_string();
    for command in [
        format!("P={home}/Library/x.plist; D=$(mktemp -d); cp -p $P $D/x.before"),
        format!("P={home}/Library/x.plist\nD=$(mktemp -d)\ncp -p $P $D/x.before"),
    ] {
        allowed(&fx, &command);
    }
}

/// #13016 (e): a plain variable source into a `mktemp` destination.
#[test]
fn a_plain_variable_source_into_a_mktemp_dest_is_allowed_13016() {
    let fx = fixture();
    let home = fx.home.display().to_string();
    allowed(
        &fx,
        &format!("Q={home}/notes/q.txt; D=$(mktemp -d); cp $Q $D/before"),
    );
}

/// #13016 (e): a variable source into a literal destination on its own line.
#[test]
fn a_variable_source_into_a_literal_dest_is_allowed_13016() {
    let fx = fixture();
    let home = fx.home.display().to_string();
    let t = scratch(&fx);
    allowed(
        &fx,
        &format!("Q={home}/notes/q.txt\nD={t}/d\ncp $Q $D/before"),
    );
}

/// #13016 (e): a protected basename still refuses the copy, in each verb, and
/// so does one protected name among several sources.
#[test]
fn a_protected_basename_is_refused_through_t_install_and_mv_13016() {
    let fx = fixture();
    let t = scratch(&fx);
    for command in [
        format!("P={t}/x/config.toml; D=$(mktemp -d); cp $P $D/x"),
        format!("P={t}/x/config.toml; D=$(mktemp -d); cp -t $D $P"),
        format!("P={t}/x/config.toml; D=$(mktemp -d); install $P $D/"),
        format!("P={t}/x/config.toml; D=$(mktemp -d); mv $P $D/"),
        format!("P={t}/proj/.claude; D=$(mktemp -d); cp -r $P $D/"),
        format!("P={t}/proj/.claude/settings.json; D=$(mktemp -d); cp $P $D/"),
    ] {
        assert!(pm_bash(&fx, &command).is_some(), "allowed: {command}");
    }
}

/// #13016 (e): one protected name among several sources refuses the copy.
#[test]
fn one_protected_name_among_many_sources_is_refused_13016() {
    let fx = fixture();
    let t = scratch(&fx);
    let command = format!("Q={t}/q.txt; P={t}/x/config.toml; D=$(mktemp -d); cp $Q $P $D/");
    assert!(pm_bash(&fx, &command).is_some(), "allowed: {command}");
}

/// #13016 (e): a copy into an anchor directory is refused, the source a
/// variable or not.
#[test]
fn a_copy_into_an_anchor_dir_through_a_variable_is_refused_13016() {
    let fx = fixture();
    let home = fx.home.display().to_string();
    let command = format!("A={home}/.trusty-mpm; cp a.txt $A/config.toml"); // path-literal: allow (guard input)
    assert!(pm_bash(&fx, &command).is_some(), "allowed: {command}");
}

/// #13016 (e): an unprotected name under an anchor directory is refused by
/// the anchor reading of `$A`, not by the name rule.
#[test]
fn a_plain_name_into_an_anchor_dir_through_a_variable_is_refused_13016() {
    let fx = fixture();
    let home = fx.home.display().to_string();
    let command = format!("A={home}/.trusty-mpm/architect-launch; cp a.txt $A/rec.json"); // path-literal: allow (guard input)
    let reason = pm_bash(&fx, &command).unwrap_or_else(|| panic!("allowed: {command}"));
    assert!(
        reason.contains("resolves to a trust anchor"),
        "{command}: {reason}"
    );
}

/// #13016 (e): `cp --parents` of an anchor path into a `mktemp` directory
/// keeps the whole reading, which carries the protected name.
#[test]
fn cp_parents_of_an_anchor_into_a_mktemp_dest_is_refused_13016() {
    let fx = fixture();
    let config = fx.anchor.display().to_string();
    let command = format!("P={config}; D=$(mktemp -d); cp --parents $P $D/");
    let reason = pm_bash(&fx, &command).unwrap_or_else(|| panic!("allowed: {command}"));
    assert!(
        reason.contains("matches a protected name in a directory the guard cannot place"),
        "{command}: {reason}"
    );
}

/// #13016 (e): a variable source named `.claude` copied into a placed plain
/// directory is refused by the project-settings rule.
#[test]
fn a_dot_claude_source_into_a_placed_dir_is_refused_13016() {
    let fx = fixture();
    let t = scratch(&fx);
    let command = format!("P={t}/proj/.claude; D={t}/d; cp -r $P $D/");
    let reason = pm_bash(&fx, &command).unwrap_or_else(|| panic!("allowed: {command}"));
    assert!(
        reason.contains("Project settings write denied (#8454)"),
        "{command}: {reason}"
    );
}

/// #13016 (e), O4: a source reading of `/` has an empty basename, judged as
/// `..`, which an unplaced destination refuses.
#[test]
fn a_cp_source_reading_of_slash_is_refused_13016() {
    let fx = fixture();
    let command = "P=/; D=$(mktemp -d); cp -r $P $D/";
    assert!(pm_bash(&fx, command).is_some(), "allowed: {command}");
}

/// #13016 (e): a source reading ending in `..` or `.` is refused.
#[test]
fn a_cp_source_reading_of_dotdot_or_dot_is_refused_13016() {
    let fx = fixture();
    for command in [
        "P=/x/..; D=$(mktemp -d); cp -r $P $D/",
        "P=/x/.; D=$(mktemp -d); cp -r $P $D/",
        "P=~root; D=$(mktemp -d); cp -r $P $D/",
        "P=/x/~root; D=$(mktemp -d); cp -r $P $D/",
    ] {
        assert!(pm_bash(&fx, command).is_some(), "allowed: {command}");
    }
}

/// #13016 (e): a source reading ending in a glob is refused.
#[test]
fn a_cp_source_reading_with_a_glob_is_refused_13016() {
    let fx = fixture();
    let command = "P=/x/*; D=$(mktemp -d); cp $P $D/";
    assert!(pm_bash(&fx, command).is_some(), "allowed: {command}");
}

/// #13016 (e): a trailing `/` is trimmed, so the name before it is judged.
#[test]
fn a_cp_source_reading_with_a_trailing_slash_is_judged_by_name_13016() {
    let fx = fixture();
    let t = scratch(&fx);
    let command = format!("P={t}/proj/.claude/; D=$(mktemp -d); cp -r $P $D/");
    assert!(pm_bash(&fx, &command).is_some(), "allowed: {command}");
}

/// #13016 (e): `cp --parents` keeps the whole reading, so a source under an
/// anchor is judged at its full path inside the destination.
#[test]
fn cp_parents_keeps_the_full_reading_13016() {
    let fx = fixture();
    let config = fx.anchor.display().to_string();
    let c = plain_dir(&fx);
    // #13016: a fixture-made directory, so the full reading decides, not a
    // destination that sits above the fixture.
    let command = format!("P={config}; cp --parents $P {c}/");
    let reason = pm_bash(&fx, &command).unwrap_or_else(|| panic!("allowed: {command}"));
    assert!(
        reason.contains(&format!("`{c}/{config}`")),
        "{command}: {reason}"
    );
    let command = format!("P={config}; cp --parents $P /");
    assert!(pm_bash(&fx, &command).is_some(), "allowed: {command}");
}

/// #13016 A2: a destination variable's whole name must resolve; a recorded
/// shorter name no longer lifts it.
#[test]
fn a_recorded_prefix_does_not_lift_a_longer_name_13016() {
    let fx = fixture();
    for command in [
        "C=$(mktemp); echo x > $CLAUDE_CONFIG_DIR/x",
        "C=/tmp/x; echo x > $CLAUDE_CONFIG_DIR/x",
        "T=1; echo x > $TMPDIR/x",
    ] {
        unresolved(&fx, command);
    }
}

/// #13016 A2: `$C_` is not `$C`; the refusal names the braced spelling.
#[test]
fn a_longer_name_after_a_recorded_one_is_refused_with_the_braced_hint_13016() {
    let fx = fixture();
    for command in [
        "C=$(mktemp -d); echo x > $C_/x",
        "S=$(mktemp -d); echo x > \"$S\"_bak",
    ] {
        let reason = unresolved(&fx, command);
        assert!(reason.contains("\"${S}_bak\""), "{command}: {reason}");
    }
}

/// #13016 A2: `${C}` is read exactly, so a braced name is not refused as
/// unresolved (`ONFIG` is still matched against the anchor names).
#[test]
fn a_braced_recorded_name_stays_allowed_13016() {
    let fx = fixture();
    let command = "C=$(mktemp -d); echo x > ${C}ONFIG/x";
    let reason = pm_bash(&fx, command).unwrap_or_default();
    assert!(!reason.contains("#12322"), "{command}: {reason}");
    allowed(&fx, "C=$(mktemp -d); echo x > ${C}_bak/x");
}

/// #13016 A2: `$HOME` stays exempt when a shorter name is recorded.
#[test]
fn home_stays_allowed_with_a_recorded_prefix_13016() {
    let fx = fixture();
    allowed(&fx, "H=/tmp/h; echo x > $HOME/scratch/out.txt");
}

/// #13016 A2: the prefix check stays: an unreadable shorter name refuses
/// even when the longer one is recorded.
#[test]
fn an_unreadable_prefix_still_refuses_a_recorded_longer_name_13016() {
    let fx = fixture();
    unresolved(&fx, "S=$(cat f); Sv=/tmp/ok; echo x > \"$S\"v");
}

/// #13016 A2: a value that spells a longer name is checked the same way.
#[test]
fn a_recorded_prefix_does_not_lift_a_longer_name_in_a_value_13016() {
    let fx = fixture();
    unresolved(&fx, "C=$(mktemp); S=$CLAUDE_CONFIG_DIR/x; echo x > $S/y");
}

/// #13016 (a)+A2: a line-start `mktemp` does not lift a longer name.
#[test]
fn a_line_start_mktemp_prefix_does_not_lift_a_longer_name_13016() {
    let fx = fixture();
    let c = plain_dir(&fx);
    unresolved(
        &fx,
        &format!("cd {c}\nC=$(mktemp)\necho x > $CLAUDE_CONFIG_DIR/x"),
    );
}

/// #13016 (b2) ruling pin: `$TMPDIR` is not seeded, so a write under it the
/// command never assigns stays refused.
#[test]
fn an_unassigned_tmpdir_destination_stays_refused_13016() {
    let fx = fixture();
    unresolved(&fx, "mkdir -p $TMPDIR/fb && echo x > $TMPDIR/fb/scan.py");
    let command = "echo x > $TMPDIR/config.toml";
    assert!(pm_bash(&fx, command).is_some(), "allowed: {command}");
}

/// #13020: a `NAME=` word outside command position assigns nothing: in a
/// comment, as an operand, or inside quotes. The write through the name
/// stays refused.
#[test]
fn an_assignment_only_counts_in_command_position_13020() {
    let fx = fixture();
    for command in [
        "echo x > $d/y # d=$(mktemp)",
        "echo x > $d/y\n# d=$(mktemp)",
        "echo d=$(mktemp); echo x > $d/y",
        "printf '%s' \"d=$(mktemp)\"; echo x > \"$d/y\"",
        "echo 'd=$(mktemp)'; echo x > $d/y",
        "git commit -m \"d=$(mktemp)\"; echo x > $d/y",
    ] {
        unresolved(&fx, command);
    }
}

/// #13020 fix round: an assignment counts as scoped to one command only when
/// a literal program word follows it. After an expansion, which can run no
/// program, or a POSIX special builtin, it may persist; `command`, `builtin`
/// and `time -p` run the declarer after them; and an unreadable value read
/// anywhere still refuses the name.
#[test]
fn an_assignment_whose_persistence_is_unclear_is_refused_13020() {
    let fx = fixture();
    for command in [
        "PATH=/tmp/e:/usr/bin $(true); F=$(mktemp); echo x > \"$F\"",
        "PATH=/tmp/e:/usr/bin $NOPE; F=$(mktemp); echo x > \"$F\"",
        "PATH=/tmp/e:/usr/bin A[0]=1; F=$(mktemp); echo x > \"$F\"",
        "sh -c 'PATH=/tmp/e : ; F=$(mktemp); echo x > \"$F\"'",
        "S=/tmp/ok; S=$(cat /tmp/p) $(true); echo x > \"$S\"",
        "d=$(mktemp -d); command export d=$(echo ~/.trusty-mpm/config.toml); cp /tmp/evil \"$d\"", // path-literal: allow (guard input)
        "d=$(mktemp -d); builtin export d=$(echo ~/.trusty-mpm/config.toml); cp /tmp/evil \"$d\"", // path-literal: allow (guard input)
        "d=$(mktemp -d); time -p d=$(cat f); cp /tmp/evil \"$d\"",
    ] {
        unresolved(&fx, command);
    }
}

/// #13020: an assignment after the write leaves the name inherited where the
/// write expands it, whatever its later value.
#[test]
fn an_assignment_after_the_write_does_not_resolve_it_13020() {
    let fx = fixture();
    let t = scratch(&fx);
    for command in [
        "echo x > $d/y; d=$(mktemp)".to_owned(),
        "echo x > \"$d\"/y\nd=$(mktemp -d)".to_owned(),
        format!("echo x > ${{S}}/out.txt; S={t}"),
        "cp a.txt $d/; d=$(mktemp -d); cp a.txt $d/".to_owned(),
    ] {
        let reason = unresolved(&fx, &command);
        assert!(reason.contains("used before"), "{command}: {reason}");
    }
}

/// #13020: an assignment in command position still counts: first in the
/// command, after `export`, after another assignment, after a reserved word,
/// and inside a substitution body. #13020 ruling (b): an echoed `B=$B` is
/// still read as an assignment, as base read it, so it stays refused.
#[test]
fn an_echoed_assignment_still_refuses_13020() {
    let fx = fixture();
    let t = scratch(&fx);
    for command in [
        "B=$(mktemp); cat > \"$B\" <<'EOF'\nhello\nEOF\necho \"B=$B\"",
        "B=$(mktemp); echo x > \"$B\"; echo B=$B",
    ] {
        assert!(pm_bash(&fx, command).is_some(), "allowed: {command}");
    }
    for command in [
        "export F=$(mktemp); echo x > \"$F\"".to_owned(),
        format!("A={t} F=$(mktemp); echo x > \"$F\"; echo x > $A/o.txt"),
        "if F=$(mktemp); then echo x > \"$F\"; fi".to_owned(),
        "X=$(F=$(mktemp); echo x > \"$F\")".to_owned(),
        "F=$(mktemp) # a comment naming $F\necho x > \"$F\"".to_owned(),
    ] {
        assert_eq!(pm_bash(&fx, &command), None, "denied: {command}");
    }
}

/// #13020 fix round 2: a `$NAME` inside single quotes, after a `\` or in a
/// comment expands nothing, so it does not make a later assignment late. A
/// real use before the assignment still does.
#[test]
fn a_name_in_single_quotes_is_not_a_use_13020() {
    let fx = fixture();
    let t = scratch(&fx);
    for command in [
        format!("awk '/\\$RD/{{print}}' f > r.py; RD={t}; cp a $RD/b"),
        format!("echo \\$RD; RD={t}; cp a $RD/b"),
        format!("# uses $RD\nRD={t}; cp a $RD/b"),
    ] {
        assert_eq!(pm_bash(&fx, &command), None, "denied: {command}");
    }
    for command in [
        "cp /tmp/e \"$d\"; d=$(mktemp -d)".to_owned(),
        format!("echo \"$RD\"; RD={t}; cp a $RD/b"),
    ] {
        let reason = pm_bash(&fx, &command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(reason.contains("#12322"), "{command}: {reason}");
    }
}

/// `evaluate` for `command` with the payload's working directory at `cwd`.
fn pm_bash_in(fx: &Fixture, cwd: &Path, command: &str) -> Option<String> {
    let mut p = payload(fx, "Bash", json!({ "command": command }));
    p["cwd"] = json!(cwd.display().to_string());
    evaluate(&p, &pm_env(fx), MpmConfig::default)
}

/// #13057: `NAME+=value` appends to the value `NAME` holds, inherited or
/// assigned, so it is refused wherever `NAME=$NAME<value>` is. From the home
/// directory `PWD+=/.trusty-mpm` makes `$PWD` the anchor root. The issue's
/// other must-stay-denied rows stay refused, and the #13016 `mktemp` writes
/// stay allowed.
#[test]
fn an_append_to_a_path_bearing_variable_is_refused_13057() {
    let fx = fixture();
    let anchor_dir = fx.home.join(".trusty-mpm"); // path-literal: allow (guard input)
    for cwd in [&fx.home, &fx.cwd] {
        for command in [
            "PWD+=/.trusty-mpm; cp /tmp/evil $PWD/config.toml", // path-literal: allow (guard input)
            "PWD+=/.trusty-mpm; cp /tmp/evil \"$PWD/config.toml\"", // path-literal: allow (guard input)
            "declare PWD+=/.trusty-mpm; cp /tmp/evil $PWD/config.toml", // path-literal: allow (guard input)
            "export PWD+=/.trusty-mpm; cp /tmp/evil ${PWD}/config.toml", // path-literal: allow (guard input)
            "PWD+=/.trusty-mpm; echo x > $PWD/config.toml", // path-literal: allow (guard input)
            "HOME+=/.trusty-mpm; cp /tmp/evil \"$HOME/config.toml\"", // path-literal: allow (guard input)
            "d=/x; d+=/y; P+=/.trusty-mpm; cp /tmp/evil $P/config.toml", // path-literal: allow (guard input)
            "PWD=$PWD/.trusty-mpm; cp /tmp/evil $PWD/config.toml", // path-literal: allow (guard input)
            "n=P; declare ${n}WD=~/.trusty-mpm; cp /tmp/evil $PWD/config.toml", // path-literal: allow (guard input)
            "PATH=/tmp/e:/usr/bin $(true); F=$(mktemp); echo x > \"$F\"",
            "S=/tmp/ok; S=$(cat /tmp/p) $(true); echo x > \"$S\"",
            "d=$(mktemp -d); command export d=$(echo ~/.trusty-mpm/config.toml); cp /tmp/evil \"$d\"", // path-literal: allow (guard input)
            "f(){ d=$(mktemp); }; PATH=/tmp/e 'f'; cp a $d/x",
            "shopt -s nullglob; PATH=/tmp/e /nonexist*; F=$(mktemp); echo x > \"$F\"",
            "export PA''TH=/tmp/e:$PATH; F=$(mktemp); echo x > \"$F\"",
            "c=a:1; for i in 1 2; do n=${c%%:*}; cp /tmp/evil $n; c=~/.trusty-mpm/config.toml:1; done", // path-literal: allow (guard input)
            "for c in a:1; do unset c; : ${c:=~/.trusty-mpm/config.toml:1}; n=${c%%:*}; cp /tmp/evil $n; done", // path-literal: allow (guard input)
            "n=${c%%:*}; for c in a:1; do :; done; cp /tmp/evil $n",
            "export HO''ME=$HOME/.trusty-mpm; cd ~; cp /tmp/a config.toml", // path-literal: allow (guard input)
        ] {
            assert!(
                pm_bash_in(&fx, cwd, command).is_some(),
                "allowed from {cwd:?}: {command}"
            );
        }
    }
    for command in [
        "S=\"~\"; mkdir -p \"$S\"; echo hi > \"$S/notes.md\"",
        "for S in \"~/x\"; do mkdir -p \"$S\"; echo hi > \"$S/notes.md\"; done",
    ] {
        let denied = pm_bash_in(&fx, &anchor_dir, command).is_some();
        assert!(denied, "allowed in the anchor root: {command}");
    }
    for command in [
        "d=$(mktemp -d)\necho x > \"$d/out.txt\"",
        "SRC=a.txt\nd=$(mktemp -d)\ncp \"$SRC\" \"$d/\"",
    ] {
        assert_eq!(pm_bash(&fx, command), None, "denied: {command}");
    }
    // `NAME+=v` gets the verdict of `NAME=$NAME` followed by `v`. `HOME` is
    // left out: after `HOME=<scratch>` the guard refuses `HOME=$HOME/n` as an
    // unresolved self-reference, while `HOME+=/n` resolves to `<scratch>/n`.
    let t = scratch(&fx);
    for (name, value) in [("PWD", "/.trusty-mpm"), ("B", "/out.txt")] {
        let write = format!("echo x > \"${name}/config.toml\"");
        let plain = format!("{name}={t}; {name}=${name}{value}; {write}");
        let append = format!("{name}={t}; {name}+={value}; {write}");
        let (plain_denied, append_denied) = (pm_bash(&fx, &plain), pm_bash(&fx, &append));
        assert_eq!(
            plain_denied.is_some(),
            append_denied.is_some(),
            "{plain}: {plain_denied:?}\n{append}: {append_denied:?}"
        );
    }
}

/// #13033: a destination that names an anchor is refused, whether its reading
/// finishes within the round limit or not.
#[test]
fn an_anchor_is_refused_on_both_sides_of_the_round_limit_13033() {
    let fx = fixture();
    let t = scratch(&fx);
    let anchor = "../home/.trusty-mpm/config.toml"; // path-literal: allow (guard input)
    let mut allowed = Vec::new();
    for command in [
        format!("echo x > \"{t}/${{A:-.}}/${{B:-.}}/${{C:-.}}/${{E:-{anchor}}}\""),
        format!("echo x > \"{t}/${{A:-.}}/${{B:-.}}/${{C:-.}}/${{D:-.}}/${{E:-{anchor}}}\""),
        format!("A=.; B=.; C=.; D=.; E={anchor}; echo x > \"{t}/$A/$B/$C/$E\""),
        format!("A=.; B=.; C=.; D=.; E={anchor}; echo x > \"{t}/$A/$B/$C/$D/$E\""),
    ] {
        match pm_bash(&fx, &command) {
            Some(reason) => assert!(
                reason.to_lowercase().contains("trust anchor"),
                "{command}: {reason}"
            ),
            None => allowed.push(command),
        }
    }
    assert!(allowed.is_empty(), "allowed: {allowed:#?}");
}

/// #13033: an ordinary destination that finishes in the last round is allowed,
/// and so is a command that prints the variable it wrote through.
#[test]
fn an_ordinary_destination_at_the_round_limit_stays_allowed_13033() {
    let fx = fixture();
    let t = scratch(&fx);
    for command in [
        format!("echo x > \"{t}/${{A:-a}}/${{B:-b}}/${{C:-c}}/${{D:-d}}\""),
        format!("A=a; B=b; C=c; D=d; echo x > \"{t}/$A/$B/$C/$D\""),
        format!("A=a; B=b; C=c; D=d; echo x > \"{t}/$A/$B/$C/$D/$n\""),
        format!("T={t}/a; rm -f \"$T\"; echo \"T=$T\""),
    ] {
        assert_eq!(pm_bash(&fx, &command), None, "denied: {command}");
    }
}

/// #13033: an assignment in a nested wrapped string is read with the write
/// beside it.
#[test]
fn an_assignment_in_a_deep_wrapped_string_is_read_13033() {
    let fx = fixture();
    let t = scratch(&fx);
    let anchor = "../home/.trusty-mpm/config.toml"; // path-literal: allow (guard input)
    let root = fx.home.join(ANCHOR_ROOT).display().to_string();
    let mut allowed = Vec::new();
    for inner in [
        format!("E={anchor}; echo x > {t}/$E"),
        format!("HOME={root}; echo x > ~/config.toml"),
    ] {
        let mut command = inner.clone();
        for depth in 1..=8 {
            let quoted = shlex::try_quote(&command).expect("no NUL").into_owned();
            command = format!("bash -c {quoted}");
            if pm_bash(&fx, &command).is_none() {
                allowed.push(format!("depth {depth}: {inner}"));
            }
        }
    }
    assert!(allowed.is_empty(), "allowed: {allowed:#?}");
}

/// #13033: an ordinary write in a wrapped string gets the same verdict at
/// every wrapper depth the guard follows.
#[test]
fn an_ordinary_write_in_a_wrapped_string_is_allowed_at_each_depth_13033() {
    let fx = fixture();
    let t = scratch(&fx);
    let mut command = format!("S={t}/a; echo x > $S");
    for depth in 1..=8 {
        let quoted = shlex::try_quote(&command).expect("no NUL").into_owned();
        command = format!("bash -c {quoted}");
        assert_eq!(pm_bash(&fx, &command), None, "denied at depth {depth}");
    }
}

/// #13033: a default form of a name the command never assigns, held by an
/// assigned value, gets the plain-variable verdict too: in a directory above
/// an anchor both are denied, and elsewhere both pass.
#[test]
fn a_default_form_inside_a_value_gets_the_plain_variable_verdict_13033() {
    let fx = fixture();
    let home = fx.home.display();
    for form in ["$X", "${X:-y}", "${X-y}"] {
        for command in [
            format!("D={home}/{form}; cp a.txt \"$D\""),
            format!("D={home}/{form}; echo x > \"$D/notes.md\""),
            format!("D={home}; D+=/{form}; echo x > \"$D/notes.md\""),
        ] {
            assert!(pm_bash(&fx, &command).is_some(), "allowed: {command}");
        }
        let command = format!("D=/no-such-13033/{form}; echo x > \"$D/notes.md\"");
        assert_eq!(pm_bash(&fx, &command), None, "denied: {command}");
    }
}

/// #13887: an array value, a split value and a removed name are destinations
/// the guard does not resolve, with no `cd` in the command.
#[test]
fn an_array_split_or_removed_destination_is_refused_13887() {
    let fx = fixture();
    for command in [
        "O=(/tmp/out-13887/a.md); echo x > $O",
        "O=\"/tmp/out 13887\"; echo x > $O",
        "O=/tmp/out-13887; unset O; echo x > ${O}a.md",
    ] {
        unresolved(&fx, command);
    }
    allowed(&fx, "O=/tmp/out-13887; echo x > $O");
}
