//! #12419: a write target spelled with a variable or glob is judged by its
//! literal directory, not refused for the expansion alone.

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

/// #12419: the logged class-A shapes, sanitised. Each names a throwaway file
/// through a variable or glob whose literal directory holds no trust anchor.
#[test]
fn a_variable_or_glob_target_outside_every_anchor_is_allowed_12419() {
    let fx = fixture();
    for command in [
        // A literal assigned to a variable earlier in the same command.
        "T=.trusty-mpm/refresh/2026-12-01.tsv && (printf '%s\\n' a; cat in.txt | sort) > $T && awk -F'\\t' '{print $1}' $T",
        "T=out.tsv && echo a > $T",
        "echo x > \"$OUT\"",
        "echo x > ${OUT}",
        // A loop writing one file per item under a scratch directory.
        "for n in 101 102 103; do gh issue view $n --json body > /tmp/x/$n.json; done",
        "echo hi > /tmp/e.$$",
        "date > /tmp/stamps/$(date +%s).log",
        "cp a.txt /tmp/scan/$f",
        "cp a.txt /tmp/scan/${f}",
        "cp $f /tmp/x/",
        "cp a.txt $S/m/lib/",
        "cat a.txt > \"$S/m/lib/out.sh\"",
        "cp a.txt $S/m/lib/*.sh",
        "echo x > out/$n.log",
        "echo x | tee /tmp/q4/$n.log",
        "sed -i '' 's/a/b/' /tmp/scan/*.txt",
        "mv /tmp/scan/*.txt /tmp/done/",
    ] {
        assert_eq!(pm_bash(&fx, command), None, "denied: {command}");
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
