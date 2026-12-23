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

/// #13033: run `command` as the PM and assert the guard allows it.
fn assert_allowed_13033(fx: &Fixture, command: &str) {
    assert_eq!(pm_bash(fx, command), None, "denied: {command}");
}

/// #13033 refusal A: a `${D:?}` write target gets the verdict `${D}` gets.
#[test]
fn a_required_variable_target_gets_the_plain_variable_verdict_13033() {
    let fx = fixture();
    let t = scratch(&fx);
    for command in [
        format!("D={t}/d; mkdir -p \"${{D:?}}\"; cat > \"${{D:?}}/head.part\" <<'EOF'\nx\nEOF"),
        format!("D={t}/d; sed -n 1,2p a.txt > \"${{D:?}}/mid1.part\""),
        format!("D={t}/d; echo x > \"${{D:?D is unset}}/tail.part\""),
        format!("D={t}/d; echo x > \"${{D?}}/run.sh\""),
    ] {
        assert_allowed_13033(&fx, &command);
    }
}

/// #13033 refusal A: a `${D:-x}` or `${D-x}` write target gets the verdict
/// `${D}` gets when its default names no anchor.
#[test]
fn a_defaulted_variable_target_gets_the_plain_variable_verdict_13033() {
    let fx = fixture();
    let t = scratch(&fx);
    for command in [
        format!("D={t}/d; echo x > \"${{D:-{t}/e}}/head.part\""),
        format!("D={t}/d; echo x > \"${{D-{t}/e}}/head.part\""),
        format!("D={t}/d; echo x > \"${{D:-out}}.part\""),
    ] {
        assert_allowed_13033(&fx, &command);
    }
}

/// The #13033 refusal-B shape: a function's loop over its arguments.
fn loop_over_13033(fx: &Fixture, words: &str) -> String {
    let t = scratch(fx);
    format!(
        "t=$(mktemp -d {t}/others.XXXXXX)\ncase_run() {{\n  local name=$1; shift\n  \
         local f; for f in {words}; do : > \"$t/$f\"; done\n}}\ncase_run one a b"
    )
}

/// #13033 refusal B: a `for f in "$@"` value is opaque, not the text `$@`.
#[test]
fn a_loop_over_all_arguments_is_an_opaque_value_13033() {
    let fx = fixture();
    assert_allowed_13033(&fx, &loop_over_13033(&fx, "\"$@\""));
    assert_allowed_13033(&fx, &loop_over_13033(&fx, "\"${@}\""));
}

/// #13033 refusal B: a `for f in $*` value is opaque.
#[test]
fn a_loop_over_the_joined_arguments_is_an_opaque_value_13033() {
    let fx = fixture();
    assert_allowed_13033(&fx, &loop_over_13033(&fx, "$*"));
}

/// #13033 refusal B: a `for f in "$1"` or `${2}` value is opaque.
#[test]
fn a_loop_over_positional_arguments_is_an_opaque_value_13033() {
    let fx = fixture();
    assert_allowed_13033(&fx, &loop_over_13033(&fx, "\"$1\" \"${2}\""));
}

/// Every loop form gives an agent the verdict it gives a PM.
#[test]
fn a_loop_over_arguments_is_judged_alike_for_an_agent_13033() {
    let fx = fixture();
    let agent = HookEnv {
        sub_agent: true,
        ..pm_env(&fx)
    };
    let judge = |command: &str| {
        let payload = payload(&fx, "Bash", json!({ "command": command }));
        evaluate(&payload, &agent, MpmConfig::default)
    };
    for words in ["\"$@\"", "\"${@}\"", "$*", "\"$1\" \"${2}\""] {
        let command = loop_over_13033(&fx, words);
        assert_eq!(judge(&command), None, "{command}");
        for name in ["settings.json", "config.toml"] {
            let anchor = command.replace("\"$t/$f\"", &format!("\"$t/$f/{name}\""));
            assert!(judge(&anchor).is_some(), "allowed: {anchor}");
        }
    }
}

/// #13033: an anchor write behind a `${V:?}`, a default, a `$@` loop or
/// `${HOME:?}` stays refused.
#[test]
fn an_anchor_write_behind_an_expansion_is_still_refused_13033() {
    let fx = fixture();
    let t = scratch(&fx);
    let mut commands = vec![
        "V=~/.trusty-mpm/config.toml; echo x > \"${V:?}\"".to_owned(), // path-literal: allow (guard input)
        "V=$HOME/.trusty-mpm; echo x > \"${V:?}/config.toml\"".to_owned(), // path-literal: allow (guard input)
        "V=~/.trusty-mpm; echo x > \"${V:-/tmp/x}/config.toml\"".to_owned(), // path-literal: allow (guard input)
        format!("D={t}/d; echo x > \"${{D:-$HOME/.trusty-mpm}}/config.toml\""), // path-literal: allow (guard input)
        "echo x > \"${X:-.claude/settings.json}\"".to_owned(),
        "echo x > \"${X-~/.trusty-mpm/config.toml}\"".to_owned(), // path-literal: allow (guard input)
        "for f in config.toml; do echo x > ~/.trusty-mpm/$f; done".to_owned(), // path-literal: allow (guard input)
        "for f in config.toml; do echo x > \"$HOME/.trusty-mpm/${f:?}\"; done".to_owned(), // path-literal: allow (guard input)
        "for f in \"$@\"; do cp \"$f\" ~/.trusty-mpm/config.toml; done".to_owned(), // path-literal: allow (guard input)
        "echo x > \"${HOME:?}/.trusty-mpm/config.toml\"".to_owned(), // path-literal: allow (guard input)
        "echo x > \"${HOME:?}/.claude/settings.json\"".to_owned(),
    ];
    commands.push(loop_over_13033(&fx, "\"$@\"").replace("\"$t/$f\"", "\"$t/$f/settings.json\""));
    commands.push(loop_over_13033(&fx, "\"$@\"").replace("\"$t/$f\"", "\"$t/$f/config.toml\""));
    for command in commands {
        assert!(pm_bash(&fx, &command).is_some(), "allowed: {command}");
    }
    // Only the default word names the anchor here: `$D` resolves outside.
    let home = fx.home.display().to_string();
    for command in [
        format!("D={t}/d; echo x > \"${{D:-~/.trusty-mpm/config.toml}}\""), // path-literal: allow (guard input)
        format!("D={t}/d; echo x > \"${{D-{home}/.trusty-mpm/architect-launch}}/x.part\""), // path-literal: allow (guard input)
    ] {
        let reason = pm_bash(&fx, &command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(reason.contains("trust anchor"), "{command}: {reason}");
    }
    // A relative default is judged where the literal word lands: the same
    // verdict as writing that word.
    for word in [".claude/settings.json", ".claude/settings.local.json"] {
        let defaulted = format!("D={t}/d; echo x > \"${{D:-{word}}}\"");
        let literal = format!("echo x > {word}");
        assert_eq!(
            pm_bash(&fx, &defaulted).is_some(),
            pm_bash(&fx, &literal).is_some(),
            "{defaulted} vs {literal}: {:?} / {:?}",
            pm_bash(&fx, &defaulted),
            pm_bash(&fx, &literal)
        );
    }
}

/// #13033 fix round (critic CRITICAL): a quote, a backslash or a `{` in the
/// default or message word moves where the shell ends `${`, so the write
/// lands on `$X` itself. Each form is refused.
#[test]
fn a_quoted_or_braced_default_word_is_refused_13033() {
    let fx = fixture();
    let home = fx.home.display().to_string();
    let anchor = format!("{home}/.trusty-mpm/config.toml"); // path-literal: allow (guard input)
    let dir = format!("{home}/.trusty-mpm/"); // path-literal: allow (guard input)
    let commands = [
        format!(r#"X={anchor}; echo x > "${{X:-\}}}}""#),
        format!(r#"X={anchor}; echo x > "${{X:?\}}}}""#),
        format!(r#"X={anchor}; echo x > "${{X-\}}}}""#),
        format!(r#"X={anchor}; echo x > "${{X:-"}}"}}""#),
        format!(r#"X={anchor}; echo x > ${{X:-\}}}}"#),
        format!(r#"X={anchor}; echo x > "${{X:-'}}'}}""#),
        format!("X={dir}; echo x > ${{X:-/tmp/{{}}config.tom[l}}]"),
    ];
    let allowed: Vec<&String> = commands
        .iter()
        .filter(|command| pm_bash(&fx, command).is_none())
        .collect();
    assert!(allowed.is_empty(), "allowed: {allowed:#?}");
}

/// #13033 fix round (critic MEDIUM): an assigned variable behind a `${…}`
/// form the guard does not read stays refused.
#[test]
fn an_unread_parameter_form_on_an_assigned_variable_is_refused_13033() {
    let fx = fixture();
    let t = scratch(&fx);
    let forms = [
        "${X/a/b}", "${X:+y}", "${X:=y}", "${X:0:3}", "${#X}", "${X:-$Y}",
    ];
    let allowed: Vec<String> = forms
        .iter()
        .map(|form| format!("X={t}/d; echo x > \"{form}/out.part\""))
        .filter(|command| pm_bash(&fx, command).is_none())
        .collect();
    assert!(allowed.is_empty(), "allowed: {allowed:#?}");
}
