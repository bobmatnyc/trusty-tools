//! #12419: a write target spelled with a variable or glob is judged by its
//! literal directory, not refused for the expansion alone.

use super::tests::{Fixture, fixture, payload, pm_env, scratch};
use super::*;
use serde_json::json;

fn pm_bash(fx: &Fixture, command: &str) -> Option<String> {
    evaluate(
        &payload(fx, "Bash", json!({ "command": command })),
        &pm_env(fx),
        MpmConfig::default,
    )
}

/// #12419: the logged class-A shapes, sanitised. Each names a throwaway file
/// through a variable or glob whose literal directory holds no trust anchor.
#[test]
fn a_variable_or_glob_target_outside_every_anchor_is_allowed_12419() {
    let fx = fixture();
    // #10429: rooted in the fixture's tempdir, so a host `/tmp/x` file cannot decide them.
    let t = scratch(&fx);
    for command in [
        // A literal assigned to a variable earlier in the same command.
        "T=.trusty-mpm/refresh/2026-12-01.tsv && (printf '%s\\n' a; cat in.txt | sort) > $T && awk -F'\\t' '{print $1}' $T".to_owned(),
        "T=out.tsv && echo a > $T".to_owned(),
        // A loop writing one file per item under a scratch directory.
        format!("for n in 101 102 103; do gh issue view $n --json body > {t}/x/$n.json; done"),
        format!("echo hi > {t}/e.$$"),
        format!("date > {t}/stamps/$(date +%s).log"),
        format!("cp a.txt {t}/scan/$f"),
        format!("cp a.txt {t}/scan/${{f}}"),
        format!("cp $f {t}/x/"),
        format!("S={t}/s; cp a.txt $S/m/lib/"),
        format!("S={t}/s; cat a.txt > \"$S/m/lib/out.sh\""),
        format!("S={t}/s; cp a.txt $S/m/lib/*.sh"),
        "echo x > out/$n.log".to_owned(),
        format!("echo x | tee {t}/q4/$n.log"),
        format!("sed -i '' 's/a/b/' {t}/scan/*.txt"),
        format!("mv {t}/scan/*.txt {t}/done/"),
    ] {
        assert_eq!(pm_bash(&fx, &command), None, "denied: {command}");
    }
    // #12322 (ruling A): a variable the command never assigns, leading the
    // destination, is refused.
    for command in ["echo x > \"$OUT\"", "echo x > ${OUT}", "cp a.txt $S/m/lib/"] {
        assert!(pm_bash(&fx, command).is_some(), "allowed: {command}");
    }
}

/// #12419: the narrowing keeps every anchor write — spelled out, through `~`,
/// `$HOME` or `${HOME}`, through a glob or variable whose literal directory is
/// an anchor directory, and through a symlink to one.
#[test]
fn a_pattern_target_in_an_anchor_directory_is_still_denied_12419() {
    let fx = fixture();
    std::os::unix::fs::symlink(fx.home.join(ANCHOR_ROOT), fx.cwd.join("link")).expect("symlink");
    for command in [
        "echo x > ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "echo x > ~/.ssh/authorized_keys",
        "echo x > ~/.trusty-mpm/$f", // path-literal: allow (guard input)
        "echo x > $HOME/.trusty-mpm/$f", // path-literal: allow (guard input)
        "echo x > ${HOME}/.trusty-mpm/$f", // path-literal: allow (guard input)
        "echo x > ~/.trusty-mpm/*.toml", // path-literal: allow (guard input)
        "echo x > $HOME/.ssh/$x",
        "echo x > ~/$f",
        "echo x > ~/.trusty-tools/trusty-mpm/$f", // path-literal: allow (guard input)
        "cp $f ~/.trusty-mpm/",                   // path-literal: allow (guard input)
        "cp $f $HOME/.trusty-mpm/",               // path-literal: allow (guard input)
        "cp a.txt ~/.trusty-mpm/architect-launch/$f", // path-literal: allow (guard input)
        "mv ~/.trusty-mpm/* /tmp/x/",             // path-literal: allow (guard input)
        "echo x > link/$f",
        "cp $f link/",
    ] {
        let reason = pm_bash(&fx, command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(
            reason.contains("resolves to a trust anchor"),
            "{command}: {reason}"
        );
    }
    // A glob over a `.claude` directory could name its settings files, and a
    // directory the guard cannot place is judged by the names it spells.
    for command in [
        "echo x > ~/.claude/*.json",
        "echo x > $D/config.toml",
        "echo x > $D/.trusty-mpm/$f",
        "echo x > $D/$f.grant",
        "cd ~ && echo x > .trusty-mpm/$f",
        "cd /tmp && echo x > *.toml",
    ] {
        assert!(pm_bash(&fx, command).is_some(), "allowed: {command}");
    }
}

/// Run `command` as the PM from `cwd`.
fn pm_bash_in(fx: &Fixture, cwd: &std::path::Path, command: &str) -> Option<String> {
    let mut p = payload(fx, "Bash", json!({ "command": command }));
    p["cwd"] = json!(cwd.display().to_string());
    evaluate(&p, &pm_env(fx), MpmConfig::default)
}

/// #12419 fix round (critic HIGH): when the directory a bare variable or glob
/// lands in is spelled — a `cd`/`pushd` target, or the session cwd — and is an
/// anchor directory, the write is refused; it is not the variable carve-out.
#[test]
fn a_bare_variable_in_an_anchor_working_directory_is_denied_12419() {
    let fx = fixture();
    let anchor_dir = fx.home.join(ANCHOR_ROOT);
    for (cwd, command) in [
        (
            &fx.cwd,
            "cd ~/.trusty-mpm && for f in config.toml; do sed -i '' s/a/b/ $f; done", // path-literal: allow (guard input)
        ),
        (&anchor_dir, "f=config.toml; echo x > $f"),
        (&anchor_dir, "echo x > $PWD/$f"),
        (&anchor_dir, "cp a.txt *.toml"),
        (&fx.cwd, "pushd ~/.trusty-mpm && echo x > $f"), // path-literal: allow (guard input)
        (&fx.cwd, "cd ~/.claude && echo x > $f.json"),
        (&fx.cwd, "cd ~ && cd .trusty-mpm && echo x > $f"), // path-literal: allow (guard input)
        // A loop body's verb is read like any other segment's.
        (
            &fx.cwd,
            "for f in a; do cp a.txt ~/.trusty-mpm/config.toml; done", // path-literal: allow (guard input)
        ),
    ] {
        let reason = pm_bash_in(&fx, cwd, command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(
            reason.contains("resolves to a trust anchor"),
            "{command}: {reason}"
        );
    }
    for command in [
        "cd /tmp/x && f=a.txt && echo x > $f",
        "cd /tmp/x && for f in a b; do sed -i '' s/a/b/ $f; done",
        "pushd /tmp/x && f=a.txt && echo x > $f",
        "f=out.tsv; echo x > $f",
    ] {
        assert_eq!(pm_bash_in(&fx, &fx.cwd, command), None, "denied: {command}");
    }
    // #12322 (ruling A): an unassigned `$f` is refused wherever it lands.
    for command in ["cd /tmp/x && echo x > $f", "pushd /tmp/x && echo x > $f"] {
        assert!(
            pm_bash_in(&fx, &fx.cwd, command).is_some(),
            "allowed: {command}"
        );
    }
}

/// #13078: a copy inside a `case` arm is read like any other segment's, so a
/// write onto a trust anchor there is refused.
#[test]
fn a_case_arm_write_onto_an_anchor_is_denied_13078() {
    let fx = fixture();
    for command in [
        "case x in x) cp a.txt ~/.trusty-mpm/config.toml ;; esac", // path-literal: allow (guard input)
        "case x in a) : ;; x) cp a.txt ~/.trusty-mpm/config.toml ;; esac", // path-literal: allow (guard input)
    ] {
        let reason = pm_bash(&fx, command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(
            reason.contains("resolves to a trust anchor"),
            "{command}: {reason}"
        );
    }
}
