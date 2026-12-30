//! #14108: a command inside a compound command's body gets the verdict it
//! gets when it is written plainly.

use super::tests::{Fixture, allowlist, fixture, payload, pm_env};
use super::*;
use crate::commands::pm_guard_bash::body_reading::{Reading, read_as};
use crate::commands::pm_guard_bash::{
    CommitVerdict, evaluate_bash_command, evaluate_destructive_delete_command,
    evaluate_main_checkout_commit_command, evaluate_main_checkout_destructive_command,
    split_shell_segments,
};
use serde_json::json;

/// Every body form, `@` standing for the command in it.
const BODIES: &[&str] = &[
    // The forms the issue names.
    "repeat 2 { @ }",
    "for i (1 2) { @ }",
    "function f { @ }; f",
    "trap '@' EXIT",
    "trap -- '@' EXIT INT",
    // Loops and conditions, zsh short forms and bash's arithmetic `for`.
    "repeat 2 {\n@\n}",
    "repeat 2\n{\n@\n}",
    "repeat $((1 + 1)) { @ }",
    "repeat $(echo 2) { @ }",
    "repeat 2 {@}",
    "repeat 2 { echo a; @ }",
    "repeat 2 { echo a; @; echo b; }",
    "for x (a b) { @ }",
    "for x (a b) {@}",
    "for x y (a b c d) { @ }",
    "for x (a b); { @ }",
    "for x in a b; { @; }",
    "for ((i=0;i<2;i++)) { @; }",
    "for ((i=0;i<2;i++)) do @; done",
    "foreach x (a b) { @ }",
    "foreach x (a b)\n@\nend",
    "select x (a b) { @ }",
    "while [[ -n $x ]] { @ }",
    "while (( i++ < 2 )) {@}",
    "while { true } { @ }",
    "while true; { @ }",
    "until (false) { @ }",
    "if [[ -n a ]] { @ }",
    "if [[ -n a && -n b ]] { @ }; :",
    "if [[ a == (a|b) ]] { @ }; :",
    "if ! [[ -n a ]] { @ }",
    "if (( 1 )) {\n  @\n}",
    "if (true) { @ }",
    "if { true } { @ }; :",
    "if (( 0 )) { echo a } else { @ }",
    "if (( 0 )) { echo a } elif (( 1 )) { @ }; :",
    // Bodies with no brace.
    "repeat 2 @",
    "repeat 2 do @; done",
    "for x (a b) @",
    "if (( 1 )) @",
    "if [[ -n a ]] then @; fi",
    "while (( i++ < 2 )) @",
    "f() @; f",
    // Try and always blocks.
    "{ @ } always { echo a }",
    "{ echo a } always { @ }",
    "{ echo a; } always {\n@\n}",
    // Function definitions.
    "f() { @ }; f",
    "f() { @; }; f",
    "f(){@}; f",
    "f () { @; }",
    "f()\n{\n@\n}\nf",
    "function f() { @; }; f",
    "function f g { @ }",
    "function { @ }",
    "() { @ } a b",
    "f() if true; then @; fi; f",
    "function f if true; then @; fi; f",
    "TRAPEXIT() { @ }",
    // A zsh `case` in braces.
    "case a { a) @;; }",
    "case a in (a) {@};; esac",
    // Groups.
    "{ @ }",
    "{@}",
    "{ true; @ }",
    "if true; then { echo a; } else @; fi",
    "if a; then if b; then c; fi else @; fi",
    // Nested.
    "repeat 1 { repeat 2 { @ } }",
    "repeat 1 repeat 2 { @ }",
    "f() { for x (a b) { if [[ -n $x ]] { @ } } }; f",
    "(repeat 2 { @ })",
    "echo $(repeat 2 { @ })",
    "echo \"$(f() { @ }; f)\"",
    "true && repeat 2 { @ }",
    "for x in a; do repeat 2 { @ }; done",
    "bash -c 'repeat 2 { @ }'",
    "repeat 2 { bash -c '@' }",
    "zsh <<'EOF'\nrepeat 2 { @ }\nEOF",
    "cat <<'EOF' > n.md; repeat 2 { @ }\nit's\nEOF",
    "repeat 2 { cat <<'EOF' > n.md\na } b\nEOF\n@ }",
    "repeat 2 \\\n{ @ }",
    // Shapes the scanner does not model: the body counts as one that runs.
    "if [ 1 ] { @ }",
    "if true { @ }",
    "for x in a b { @ }",
    "repeat 2 { @",
];

fn bash(fx: &Fixture, command: &str) -> Option<String> {
    let p = payload(fx, "Bash", json!({ "command": command }));
    evaluate(&p, &pm_env(fx), || allowlist(fx))
}

/// `body` with `inner` in it; `None` when the two quote each other.
fn filled(body: &str, inner: &str) -> String {
    body.replace('@', inner)
}

fn assert_no_rows(what: &str, rows: Vec<String>) {
    assert!(rows.is_empty(), "{what}:\n{}", rows.join("\n"));
}

/// 🔴 REGRESSION (#14108): each body form let an anchor write through.
#[test]
fn an_anchor_write_in_a_body_is_denied_14108() {
    let fx = fixture();
    let mut allowed = Vec::new();
    for body in BODIES {
        for write in [
            "tee ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
            "cp a.txt ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
            "echo x > ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
            "rm ~/.trusty-mpm/config.toml",  // path-literal: allow (guard input)
        ] {
            let command = filled(body, write);
            assert!(bash(&fx, write).is_some(), "plain `{write}`");
            if bash(&fx, &command).is_none() {
                allowed.push(format!("ALLOWED {command:?}"));
            }
        }
    }
    assert_no_rows("anchor writes the guard allowed", allowed);
}

/// A variable set inside or before the body resolves there.
#[test]
fn an_assigned_anchor_in_a_body_is_denied_14108() {
    let fx = fixture();
    let mut allowed = Vec::new();
    for command in [
        "d=~/.trusty-mpm/config.toml; repeat 2 { tee $d }", // path-literal: allow (guard input)
        "repeat 2 { d=~/.trusty-mpm/config.toml; tee $d }", // path-literal: allow (guard input)
        "repeat 2 { bash -c 'd=~/.trusty-mpm/config.toml; tee $d' }", // path-literal: allow (guard input)
        "repeat 2 { cd ~/.trusty-mpm; tee config.toml }", // path-literal: allow (guard input)
    ] {
        if bash(&fx, command).is_none() {
            allowed.push(format!("ALLOWED {command:?}"));
        }
    }
    assert_no_rows("anchor writes the guard allowed", allowed);
}

/// A body with no guarded write keeps its allow, in every form.
#[test]
fn a_harmless_body_keeps_its_verdict_14108() {
    let fx = fixture();
    let mut denied = Vec::new();
    for body in BODIES {
        for inner in ["echo hi", "tee out.txt", "cp a.txt b.txt", "ls -la src"] {
            let command = filled(body, inner);
            if let Some(reason) = bash(&fx, &command) {
                denied.push(format!("DENIED {command:?}: {reason}"));
            }
        }
    }
    assert_no_rows("harmless bodies the guard refused", denied);
}

/// The PM's own Bash rules read the same bodies.
#[test]
fn the_pm_rules_judge_a_body_14108() {
    let mut allowed = Vec::new();
    // These rules read a segment's first word as its program, and 2.0.0 does
    // not look past `do`, `then`, `else` or a `case` pattern in any command.
    let unread = |body: &str| {
        let words = ["do @", "then @", "else @", "{ a) @"];
        words.iter().any(|word| body.contains(word))
    };
    for body in BODIES {
        for inner in ["make all", "curl http://x.test", "git apply x.patch"] {
            if unread(body) {
                continue;
            }
            let command = filled(body, inner);
            if evaluate_bash_command(&command).is_none() {
                allowed.push(format!("ALLOWED {command:?}"));
            }
        }
        let command = filled(body, "rm -rf /");
        if evaluate_destructive_delete_command(&command, Path::new("/w")).is_none() {
            allowed.push(format!("ALLOWED {command:?}"));
        }
    }
    assert_no_rows("commands the PM rules allowed", allowed);
}

/// Every form of a command in round brackets, `@` standing for the command.
const GROUPS: &[&str] = &[
    "(@)",
    "( @ )",
    "(\n@\n)",
    "(@) 2>/dev/null",
    "(true; @)",
    "(@; true)",
    "( (@) )",
    "((@); true)",
    "{ (@); }",
    "! (@)",
    "time (@)",
    "coproc (@)",
    "true && (@)",
    "repeat 2 (@)",
    "repeat 2 ( @ )",
    "f() (@); f",
    "f () ( @ )",
    "function f (@); f",
    "function f() (@); f",
    "() (@)",
    "for x (a b) (@)",
    "if (@); then :; fi",
    "if true; then (@); fi",
    "if [[ -n a ]] (@)",
    "while (( 1 )) (@)",
    "for i in 1; do (@); done",
    "case a in (a) (@);; esac",
    "case a in a) (@);; esac",
    "(case a in a) true;; esac; @)",
    "echo $( (@) )",
    "bash -c '(@)'",
    "eval '(@)'",
    "trap '(@)' EXIT",
];

/// 🔴 REGRESSION (#14108): the PM Bash rule and the delete rule read a `(`
/// glued to a program as part of its name.
#[test]
fn a_command_in_round_brackets_is_judged_as_written_plainly_14108() {
    let deletes =
        |command: &str| evaluate_destructive_delete_command(command, Path::new("/w")).is_some();
    let (programs, delete) = (["make", "make all", "curl http://x.test"], "rm -rf .git");
    assert!(deletes(delete), "plain `{delete}`");
    let mut allowed = Vec::new();
    for group in GROUPS {
        for inner in programs {
            assert!(evaluate_bash_command(inner).is_some(), "plain `{inner}`");
            let command = filled(group, inner);
            if evaluate_bash_command(&command).is_none() {
                allowed.push(format!("ALLOWED {command:?}"));
            }
        }
        let command = filled(group, delete);
        if !deletes(&command) {
            allowed.push(format!("ALLOWED {command:?}"));
        }
        for inner in ["ls -la", "git status"] {
            let command = filled(group, inner);
            if evaluate_bash_command(&command).is_some() || deletes(&command) {
                allowed.push(format!("DENIED {command:?}"));
            }
        }
    }
    assert_no_rows("commands off the verdict they have plainly", allowed);
}

/// 🔴 REGRESSION (#14108): only two spellings of an empty parameter list
/// started a body that has no brace.
#[test]
fn a_function_body_is_judged_behind_any_parameter_blanks_14108() {
    let mut allowed = Vec::new();
    for blanks in ["", " ", "  ", "    ", "\t", " \t "] {
        for head in ["f(#) @; f", "f (#) @; f", "f (#) (@); f", "f(#)\n@\nf"] {
            let form = head.replace('#', blanks);
            let make = filled(&form, "make all");
            if evaluate_bash_command(&make).is_none() {
                allowed.push(format!("ALLOWED {make:?}"));
            }
            let delete = filled(&form, "rm -rf .git");
            if evaluate_destructive_delete_command(&delete, Path::new("/w")).is_none() {
                allowed.push(format!("ALLOWED {delete:?}"));
            }
            for plain in ["ls -la", "git status"] {
                let command = filled(&form, plain);
                if evaluate_bash_command(&command).is_some() {
                    allowed.push(format!("DENIED {command:?}"));
                }
            }
        }
    }
    assert_no_rows("function bodies off their plain verdict", allowed);
}

/// Round brackets that hold no command, or one the rules allow.
#[test]
fn round_brackets_that_hold_no_command_keep_their_verdict_14108() {
    let mut denied = Vec::new();
    for command in [
        // Subshells.
        "(cd sub && ls) && echo ok",
        "(cd sub; git status); echo done",
        "(rm -rf build)",
        "for x in a b; do (echo $x); done",
        // Arrays.
        "a=(make all)",
        "a+=(make)",
        "a=(rm -rf .git)",
        "a=()",
        // Arithmetic and tests.
        "(( make = 1 ))",
        "(( (make) + 1 ))",
        "echo $((1 + (2)))",
        "for ((i=0;i<2;i++)) { echo a }",
        "if (( (a) == 1 )); then echo a; fi",
        "[[ $x == (make|test) ]] && echo a",
        // `case` patterns.
        "case $1 in make) echo a;; (pytest) echo b;; esac",
        "case $1 in (make|test) echo a;; (a|make) echo b;; esac",
        "case $1 in\n(a|make)\necho a\n;;\nesac",
        "case a in (b) case c in (make|d) echo a;; esac;; (rm|make) echo b;; esac",
        // Word lists, globs and text.
        "for x (make test) echo $x",
        "ls *(make)",
        "echo '(make all)'",
        "git commit -m 'fix (make all)'",
        "git commit -F - <<'EOF'\n(make all)\nEOF",
        "ls # (make all)",
    ] {
        if evaluate_bash_command(command).is_some()
            || evaluate_destructive_delete_command(command, Path::new("/w/a/b")).is_some()
        {
            denied.push(format!("DENIED {command:?}"));
        }
    }
    assert_no_rows("ordinary commands the rules refused", denied);
}

/// A `cd` in a subshell lifts no refusal the other readings give.
#[test]
fn a_cd_in_round_brackets_lifts_no_delete_refusal_14108() {
    for command in [
        "(cd /wt/a/b); rm -rf *",
        "(cd /wt/a/b); repeat 2 { rm -rf * }",
    ] {
        let refused = evaluate_destructive_delete_command(command, Path::new("/")).is_some();
        assert!(refused, "{command}");
    }
}

/// Whether the delete rule refuses `command` run in the directory `cwd`.
fn deletes_from(cwd: &str, command: &str) -> bool {
    evaluate_destructive_delete_command(command, Path::new(cwd)).is_some()
}

/// A checkout: `rm -rf dist` is harmless in it and refused one level up.
const CHECKOUT: &str = "/r/.worktrees/x";

/// 🔴 REGRESSION (#14108): a `cd` in round brackets moved the commands behind
/// them too.
#[test]
fn a_cd_in_round_brackets_ends_with_them_14108() {
    assert!(!deletes_from(CHECKOUT, "rm -rf dist"));
    assert!(deletes_from("/r/.worktrees", "rm -rf dist"));
    let mut denied = Vec::new();
    for command in [
        "(cd .. && ls); rm -rf dist",
        "(cd ..) && rm -rf dist",
        "( cd ..\nls\n)\nrm -rf dist",
        "(cd ..; ls; ); rm -rf dist",
        "(cd .. && ls) 2>/dev/null; rm -rf dist",
        "(true; (cd ..; ls)); rm -rf dist",
        "((cd ..; ls); rm -rf dist)",
        "(cd ..; (ls)); (rm -rf dist)",
        "f() (cd ..; ls); f; rm -rf dist",
        "repeat 2 (cd ..; ls); rm -rf dist",
        "if (cd ..; ls); then rm -rf dist; fi",
        "bash -c '(cd .. && ls)'; rm -rf dist",
        "(bash -c 'cd .. && ls'); rm -rf dist",
        "(cd / && ls); rm -rf Users",
        "(cd /Users && ls); rm -rf someone",
        "(cd ~ && ls); (rm -rf build)",
    ] {
        if deletes_from(CHECKOUT, command) {
            denied.push(format!("DENIED {command:?}"));
        }
    }
    if deletes_from("/r/a", "(cd ~ && ls); rm -rf .") {
        denied.push("DENIED a delete behind a cd to the home".to_owned());
    }
    assert_no_rows("deletes judged from inside a closed subshell", denied);
}

/// A delete in round brackets is judged where their `cd` moved it.
#[test]
fn a_delete_in_round_brackets_follows_its_cd_14108() {
    let mut allowed = Vec::new();
    for command in [
        "(cd ..; rm -rf dist)",
        "(cd .. && rm -rf dist); ls",
        "(cd ..; (rm -rf dist))",
        "(cd ..; (true; (rm -rf dist)))",
        "(true; (cd ..; rm -rf dist))",
        "(cd ..; (cd sub; ls); rm -rf dist)",
        "(cd ..; { rm -rf dist; })",
        "f() (cd ..; rm -rf dist); f",
        "repeat 2 (cd ..; rm -rf dist)",
        "bash -c '(cd ..; rm -rf dist)'",
        "(ls); (cd ..; rm -rf dist)",
        "(cd /; rm -rf Users)",
    ] {
        if !deletes_from(CHECKOUT, command) {
            allowed.push(format!("ALLOWED {command:?}"));
        }
    }
    assert_no_rows("deletes not judged where they run", allowed);
}

/// A `cd` outside round brackets moves what follows, and so does one in
/// brackets whose end the guard cannot find.
#[test]
fn a_cd_outside_round_brackets_still_moves_what_follows_14108() {
    let mut allowed = Vec::new();
    for command in [
        "cd ..; rm -rf dist",
        "{ cd ..; }; rm -rf dist",
        "{ (ls); cd ..; }; rm -rf dist",
        "repeat 1 { cd .. }; rm -rf dist",
        "cd ..; (ls); rm -rf dist",
        "cd ..; (rm -rf dist)",
        "cd ..; (cd sub; ls); rm -rf dist",
        // No end: never closed, or a `)` that is left over.
        "(cd ..; rm -rf dist",
        "(cd ..; ls; repeat 2 (true; rm -rf dist)",
        "(cd ..; case a { a) true;; }; rm -rf dist)",
    ] {
        if !deletes_from(CHECKOUT, command) {
            allowed.push(format!("ALLOWED {command:?}"));
        }
    }
    assert_no_rows("deletes the rule allowed", allowed);
}

/// Text that is not a body: allowed, and cut into no extra segment.
#[test]
fn text_that_is_no_body_keeps_its_verdict_14108() {
    let fx = fixture();
    let mut wrong = Vec::new();
    for command in [
        // Brace expansion.
        "echo {a,b}",
        "cp src/{a,b}.rs out/",
        "ls {a,b} {c,d}",
        "mkdir -p x/{a,b}/{c..e}",
        "git show stash@{0}",
        "git log @{u}..",
        // Parameters.
        "echo ${HOME} ${x:-a b} ${#y}",
        "grep x ${IN:-in.txt}",
        "out=out.txt; tee ${out}",
        // Quoted braces.
        "echo 'repeat 2 { tee ~/.trusty-mpm/config.toml }'", // path-literal: allow (guard input)
        "echo \"f() { tee ~/.trusty-mpm/config.toml }\"",    // path-literal: allow (guard input)
        "git commit -m 'fix: f() { rm ~/.trusty-mpm/config.toml }'", // path-literal: allow (guard input)
        "echo \\{ a \\}",
        // Here-document data.
        "cat > n.md <<'EOF'\nrepeat 2 { tee ~/.trusty-mpm/config.toml }\nEOF", // path-literal: allow (guard input)
        "cat > n.md <<EOF\nf() { tee ~/.trusty-mpm/config.toml }\nEOF", // path-literal: allow (guard input)
        // JSON.
        "echo '{\"a\": {\"b\": 1}}' > out.json",
        "gh api x -f q='{ a { b } }'",
        "jq -n '{a: 1, b: {c: 2}}' > out.json",
        // `find -exec` and `xargs -I{}`.
        "find . -name '*.rs' -exec grep -l x {} \\;",
        "find . -exec grep x {} +",
        "find . | xargs -I{} echo {}",
        "find . | xargs -I {} grep x {}",
        // awk, jq and python programs.
        "awk '{ print $1 }' f",
        "awk 'BEGIN { x = 1 } { print x > \"/dev/stderr\" }' f",
        "jq '.[] | select(.a) | { b }' f.json",
        "python3 -c 'd = { 1: 2 }; print(d)'",
        // Words an operand may hold.
        "echo for x in a { b",
        "ls # repeat 2 { tee x }",
        "arr=(a b)",
        "arr=()",
        "trap - EXIT",
        "trap '' INT",
    ] {
        if let Some(reason) = bash(&fx, command) {
            wrong.push(format!("DENIED {command:?}: {reason}"));
        }
        let segments = read_as(Reading::Bodies, || split_shell_segments(command));
        if segments.iter().any(|s| s.trim().starts_with("tee ~")) {
            wrong.push(format!("CUT {command:?}: {segments:?}"));
        }
    }
    // 2.0.0 refuses a destination it cannot resolve (#12322), and still does.
    let unresolved = bash(&fx, "tee ${OUT:-out.txt}").unwrap_or_default();
    if !unresolved.contains("#12322") {
        wrong.push(format!(
            "`tee ${{OUT:-out.txt}}` not #12322: {unresolved:?}"
        ));
    }
    // Two already-judged forms bodies must not change.
    for command in [
        "for f in {1..3} {a,b}; do echo $f; done",
        "if [ -f a ]; then { echo a; }; fi",
        "while read -r l; do echo \"${l}\"; done < f",
        "{ echo a; echo b; } > out.txt 2>&1",
        "tmp=$(mktemp -d); trap 'rm -rf \"$tmp\"' EXIT; echo \"$tmp\"",
    ] {
        if let Some(reason) = bash(&fx, command) {
            wrong.push(format!("DENIED {command:?}: {reason}"));
        }
    }
    assert_no_rows("rows whose verdict changed", wrong);
}

/// A bash operand `}` is still an operand: the uncut segment is judged too.
#[test]
fn a_brace_operand_hides_no_destination_14108() {
    let fx = fixture();
    for command in [
        "{ cp a } ~/.trusty-mpm/config.toml; }", // path-literal: allow (guard input)
        "{ cp a b} ~/.trusty-mpm/config.toml; }", // path-literal: allow (guard input)
        "{ cp a } else ~/.trusty-mpm/config.toml; }", // path-literal: allow (guard input)
        "cp (a|b) { ~/.trusty-mpm/config.toml",  // path-literal: allow (guard input)
        "cp *(N) ~/.trusty-mpm/config.toml",     // path-literal: allow (guard input)
    ] {
        assert!(bash(&fx, command).is_some(), "{command:?}");
    }
}

/// The git rules of a main checkout refuse the same command in a body.
#[test]
fn the_git_rules_judge_a_body_14108() {
    let main = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(main.path().join(".git")).expect("mkdir .git");
    let commits = |command: &str| {
        matches!(
            evaluate_main_checkout_commit_command(command, main.path()),
            Some(CommitVerdict::Deny(_))
        )
    };
    let discards =
        |command: &str| evaluate_main_checkout_destructive_command(command, main.path()).is_some();
    let (commit, reset) = ("git commit -am x", "git reset --hard");
    assert!(commits(commit) && discards(reset), "plain");
    let mut allowed = Vec::new();
    // A plain `echo $(git commit)` is not read by these rules either.
    let substituted = |body: &&&str| body.starts_with("echo ") && body.contains("$(");
    for body in BODIES.iter().filter(|body| !substituted(body)) {
        let command = filled(body, commit);
        if !commits(&command) {
            allowed.push(format!("ALLOWED {command:?}"));
        }
        let command = filled(body, reset);
        if !discards(&command) {
            allowed.push(format!("ALLOWED {command:?}"));
        }
    }
    assert_no_rows("git commands the rules allowed", allowed);
}

/// A `cd` in a body may not have run, so it clears no later commit; a commit
/// a body aims at a linked worktree keeps its allow.
#[test]
fn a_body_places_a_commit_as_plain_text_does_14108() {
    let main = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(main.path().join(".git")).expect("mkdir .git");
    let wt = main.path().join(".claude/worktrees/agent-a");
    std::fs::create_dir_all(&wt).expect("mkdir wt");
    std::fs::write(wt.join(".git"), "gitdir: /elsewhere").expect("write .git");
    let wt = wt.display();
    let denied = |command: &str| {
        matches!(
            evaluate_main_checkout_commit_command(command, main.path()),
            Some(CommitVerdict::Deny(_))
        )
    };
    for command in [
        format!("if [[ x ]] {{ cd {wt} }}; git commit -am x"),
        format!("repeat 0 {{ cd {wt} }}; git commit -am x"),
        format!("f() {{ cd {wt} }}; git commit -am x"),
    ] {
        assert!(denied(&command), "{command}");
    }
    let command = format!("repeat 1 {{ git -C {wt} commit -am x }}");
    assert!(!denied(&command), "{command}");
}

/// Forms no shell in [`BODIES`] has and the scanner does not model.
const UNLISTED: &[&str] = &[
    "unless 2 { @ }",
    "unless 2 {@}",
    "unless{ @ }",
    "with x in y { @ }",
    "loop 3 times { @; }",
    "attempt { echo a } rescue { @ }",
    "defer 1 { defer 2 { @ } }",
    "parfor x of y do @",
    "guard x else @",
    "bash -c 'unless 2 { @ }'",
    // Accepted (Architect): unquoted operands may be a body no one listed.
    "echo repeat 2 { @",
];

/// 🔴 #14108: a body the guard cannot read that names a protected file is
/// refused, whatever starts it, at each spelling the plain rule reads.
#[test]
fn an_unlisted_form_hides_no_anchor_write_14108() {
    let fx = fixture();
    let mut wrong = Vec::new();
    for body in UNLISTED {
        for write in [
            "tee ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
            "tee $HOME/.trusty-mpm/config.toml", // path-literal: allow (guard input)
            "cp a.txt ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
            "rm ~/.trusty-mpm/config.toml",  // path-literal: allow (guard input)
            "cd ~/.trusty-mpm; tee config.toml", // path-literal: allow (guard input)
            "d=~/.trusty-mpm/config.toml; tee $d", // path-literal: allow (guard input)
        ] {
            let command = filled(body, write);
            if bash(&fx, &command).is_none() {
                wrong.push(format!("ALLOWED {command:?}"));
            }
        }
        // A read, a harmless write and an unresolved name stay allowed.
        for inner in [
            "cat ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
            "tee out.txt",
            "tee $x",
        ] {
            let command = filled(body, inner);
            if let Some(reason) = bash(&fx, &command) {
                wrong.push(format!("DENIED {command:?}: {reason}"));
            }
        }
    }
    assert_no_rows("rows off their verdict", wrong);
    // The fallback decides these: the modelled bodies alone do not.
    let command = "unless 2 { tee ~/.trusty-mpm/config.toml }"; // path-literal: allow (guard input)
    assert_eq!(read_as(Reading::Bodies, || bash(&fx, command)), None);
}

/// Commands of ordinary sessions.
const ORDINARY: &[&str] = &[
    "git status --short && git log --oneline -5",
    "git diff origin/main...HEAD --stat | tail -3",
    "git add src/a.rs && git commit -m 'fix: { a } then b'",
    "git show HEAD@{1}:src/a.rs > a.rs",
    "git stash list | grep 'stash@{0}'",
    "git log --format='%H {%s}' | head -3",
    "git -C /repo rev-parse HEAD@{u}",
    "for b in a b; do git branch -D \"$b\"; done",
    "if git diff --quiet; then echo clean; else echo dirty; fi",
    "cargo check -p x 2>&1 | tail -5",
    "cargo test -p x --no-fail-fast > out.log 2>&1; echo \"EXIT=$?\"",
    "cargo clippy -p x --all-targets -- -D warnings",
    "if cargo fmt --check; then echo ok; fi",
    "for c in a b; do cargo check -p $c || break; done",
    "gh pr view 12 --json state,mergeable --jq '{s: .state}'",
    "gh pr checks 12 | awk '{print $1, $2}'",
    "gh issue view 7 --comments | sed -n '1,40p'",
    "gh api repos/o/r/issues --jq '.[] | select(.a) | {n: .number}'",
    "rg -n 'fn main\\(\\) \\{' src -g '*.{rs,toml}'",
    "rg -l 'do \\{ tee x \\}' | head",
    "grep -rn \"then {\" src | wc -l",
    "find . -name '*.rs' -exec grep -l x {} \\;",
    "find . -name '*.o' -exec rm {} +",
    "find . -type f | xargs -I{} cp {} out/",
    "jq '{a: .b, c: {d: 1}}' f.json > g.json",
    "jq -r '.[] | if .a then .b else .c end' f.json",
    "awk 'BEGIN { n = 0 } { n += $1 } END { print n }' f",
    "awk '{ if ($1) { print $2 } else { print $3 } }' f",
    "python3 - <<'EOF'\nd = {'a': 1}\nprint(d if d else {})\nEOF",
    "python3 -c 'print({k: 1 for k in (1, 2)})'",
    "cat > notes.md <<'EOF'\nif x { then } do it's\nEOF",
    "cat <<EOF > out.json\n{\"a\": \"$x\"}\nEOF",
    "for f in *.rs; do echo \"$f\"; done",
    "for i in {1..3}; do echo $i; done",
    "for f in a b; do cp $f.txt out/$f.txt; done",
    "while read -r l; do echo \"$l\"; done < f",
    "while true; do sleep 1; break; done",
    "until test -f done; do sleep 1; done",
    "f() { echo \"$1\"; }; f a",
    "function g { ls -la; }; g",
    "log() {\n  echo \"$@\"\n}\nlog hi",
    "tmp=$(mktemp -d); trap 'rm -rf \"$tmp\"' EXIT; echo \"$tmp\"",
    "tmp=$(mktemp -d)\ntrap 'rm -rf \"$tmp\"' EXIT\ncp a.txt \"$tmp/a\"",
    "trap 'echo done' EXIT INT; ls",
    "[ -d x ] || { mkdir x; echo made; }",
    "{ echo a; echo b; } > out.txt",
    "(cd sub && ls) && echo ok",
    "case $x in a) echo 1;; *) echo 2;; esac",
    "mkdir -p x/{a,b} && ls x/{a,b}",
    "echo ${x:-{a} } ${#y}",
    "ps aux | grep '[t]m' | awk '{print $2}'",
];

/// Each ordinary command gets, from every rule that reads bodies, the verdict
/// 2.0.0 gives it.
#[test]
fn ordinary_commands_keep_their_verdict_14108() {
    assert!(ORDINARY.len() >= 40);
    let fx = fixture();
    let main = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(main.path().join(".git")).expect("mkdir .git");
    let verdicts = |command: &str| {
        [
            bash(&fx, command).is_some(),
            evaluate_bash_command(command).is_some(),
            evaluate_destructive_delete_command(command, Path::new("/w/a/b")).is_some(),
            evaluate_main_checkout_destructive_command(command, main.path()).is_some(),
            matches!(
                evaluate_main_checkout_commit_command(command, main.path()),
                Some(CommitVerdict::Deny(_))
            ),
        ]
    };
    let mut wrong = Vec::new();
    for command in ORDINARY {
        // The reading 2.0.0 had: separators only.
        let before = read_as(Reading::Separators, || verdicts(command));
        let now = verdicts(command);
        if now != before {
            wrong.push(format!("{command:?}: {before:?} became {now:?}"));
        }
    }
    assert_no_rows("rows whose verdict changed", wrong);
}

/// A `cd` in a body that may never run lifts no refusal. 2.0.0 refuses each
/// row, from `/`.
#[test]
fn a_cd_in_a_body_lifts_no_delete_refusal_14108() {
    for command in [
        "repeat 0 { cd /wt/a/b }; rm -rf *",
        "f() { cd /wt/a/b }; rm -rf *",
        "trap 'cd /wt/a/b' EXIT; rm -rf *",
        "if false; then cd /wt/a/b; fi; rm -rf *",
    ] {
        let refused = || evaluate_destructive_delete_command(command, Path::new("/")).is_some();
        assert!(read_as(Reading::Separators, refused), "2.0.0: {command}");
        assert!(refused(), "{command}");
    }
}

/// A `trap` that removes its own scratch directory stays allowed, as 2.0.0
/// allows it, by the anchor rule and by the delete rule.
#[test]
fn a_trap_cleanup_stays_allowed_14108() {
    let fx = fixture();
    for command in [
        "tmp=$(mktemp -d); trap 'rm -rf \"$tmp\"' EXIT; echo \"$tmp\"",
        "tmp=$(mktemp -d)\ntrap 'rm -rf \"$tmp\"' EXIT\nls \"$tmp\"",
    ] {
        assert_eq!(bash(&fx, command), None, "{command}");
        let deleted = evaluate_destructive_delete_command(command, Path::new("/w"));
        assert!(deleted.is_none(), "{command}");
    }
}

/// 🔴 REGRESSION (#14108, ruling D-14108v): a destination in a body the guard
/// cannot resolve gets the verdict 2.0.0 gives it, in every form.
#[test]
fn an_unresolved_destination_in_a_body_keeps_its_verdict_14108() {
    let fx = fixture();
    let mut wrong = Vec::new();
    for body in BODIES {
        for write in [
            "tee \"$1\"",
            "tee $out",
            "tee \"$1/config.toml\"",
            "cp a.txt \"$1\"",
            "mv a.txt $out",
            "xargs cp -t \"$1\"",
            "xargs cp a",
            "rm \"$1/config.toml\"",
            "chmod +x \"$1/config.toml\"",
            "mv \"$1/config.toml\" out",
            "sed -i s/a/b/ \"$1\"",
            "cd \"$1\"; tee config.toml",
            "echo x > \"$1\"",
        ] {
            let command = filled(body, write);
            let before = read_as(Reading::Separators, || bash(&fx, &command)).is_some();
            let now = bash(&fx, &command);
            if now.is_some() != before {
                wrong.push(format!("{command:?}: 2.0.0 denies={before}, now {now:?}"));
            }
        }
    }
    assert_no_rows("rows off the 2.0.0 verdict", wrong);
    // 2.0.0 allows these, so the rows above are not all refusals.
    for command in [
        "function f { tee \"$1\"; }",
        "repeat 2 { tee \"$1\" }",
        "for x (a b) { cp a.txt $out }",
        "if [[ -n a ]] { tee \"$1/config.toml\" }",
    ] {
        assert_eq!(bash(&fx, command), None, "{command}");
    }
}

/// #14108: an unresolved destination hides no protected file named beside it
/// in the same body, and `$HOME` is a path the guard reads.
#[test]
fn a_protected_file_beside_an_unresolved_one_in_a_body_is_denied_14108() {
    let fx = fixture();
    let mut allowed = Vec::new();
    for body in BODIES {
        for write in [
            "tee \"$1\" ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
            "tee ~/.trusty-mpm/config.toml \"$1\"", // path-literal: allow (guard input)
            "tee \"$1\"; tee ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
            "tee ~/.trusty-mpm/config.toml; tee \"$1\"", // path-literal: allow (guard input)
            "tee $HOME/.trusty-mpm/config.toml",    // path-literal: allow (guard input)
        ] {
            let command = filled(body, write);
            if bash(&fx, &command).is_none() {
                allowed.push(format!("ALLOWED {command:?}"));
            }
        }
    }
    assert_no_rows("anchor writes the guard allowed", allowed);
}

/// #14108: outside a body an unresolved destination is refused as before,
/// alone and beside a body.
#[test]
fn an_unresolved_destination_outside_a_body_stays_refused_14108() {
    let fx = fixture();
    for command in [
        "tee \"$1\"",
        "cp a.txt \"$1\"",
        "repeat 2 { echo a }; tee \"$1\"",
        "tee \"$1\"; repeat 2 { echo a }",
        "repeat 2 { tee \"$1\" }; tee \"$1\"",
        "f() { tee \"$1\"; }; tee \"$1\"",
    ] {
        let reason = bash(&fx, command).unwrap_or_default();
        assert!(reason.contains("#12322"), "{command}: {reason:?}");
    }
}

/// Each command 2.0.0 allows and the bodies still refuse. The rows use
/// `function f {`: 2.0.0 reads the first command after `f() {` itself.
fn assert_refused_in_a_body(fx: &Fixture, commands: &[&str]) {
    for command in commands {
        let before = read_as(Reading::Separators, || bash(fx, command));
        assert_eq!(before, None, "2.0.0: {command}");
        assert!(bash(fx, command).is_some(), "{command}");
    }
}

/// Each command 2.0.0 allows and the bodies leave alone.
fn assert_allowed_as_before(fx: &Fixture, commands: &[&str]) {
    for command in commands {
        let before = read_as(Reading::Separators, || bash(fx, command));
        assert_eq!(before, None, "2.0.0: {command}");
        assert_eq!(bash(fx, command), None, "{command}");
    }
}

/// #14108 row 1: a literal path into a protected directory is refused,
/// whatever the variable after it holds, also after a `cd` there.
#[test]
fn a_variable_in_a_protected_directory_in_a_body_is_denied_14108() {
    assert_refused_in_a_body(
        &fixture(),
        &[
            "function f { tee ~/.trusty-mpm/$x; }", // path-literal: allow (guard input)
            "function f { cp a.txt ~/.trusty-mpm/$x; }", // path-literal: allow (guard input)
            "function f { rm ~/.trusty-mpm/$x; }",  // path-literal: allow (guard input)
            "function f { cd ~/.trusty-mpm; tee zq$x; }", // path-literal: allow (guard input)
        ],
    );
}

/// #14108: a `cd` the guard reads places the write after it, also when one it
/// cannot read follows.
#[test]
fn a_write_after_a_resolved_cd_in_a_body_is_denied_14108() {
    assert_refused_in_a_body(
        &fixture(),
        &[
            "function f { cd ~/.trusty-mpm; tee config.toml; }", // path-literal: allow (guard input)
            "repeat 2 { cd ~/.trusty-mpm }; repeat 2 { cd \"$1\" }; tee config.toml", // path-literal: allow (guard input)
        ],
    );
}

/// #14108 row 2: a protected name after a `cd` that reaches no protected
/// directory the guard can read.
#[test]
fn a_protected_name_after_an_unknown_cd_in_a_body_keeps_its_verdict_14108() {
    assert_allowed_as_before(
        &fixture(),
        &[
            "function f { cd \"$1\"; tee config.toml; }",
            "function f { cd sub; tee config.toml; }",
        ],
    );
}

/// #14108 rows 3 and 4: a delete, a mode change and a rename of a protected
/// name under a variable.
#[test]
fn a_protected_name_under_a_variable_in_a_body_keeps_its_verdict_14108() {
    assert_allowed_as_before(
        &fixture(),
        &[
            "function f { rm \"$1/config.toml\"; }",
            "function f { chmod +x \"$1/config.toml\"; }",
            "function f { mv \"$1/config.toml\" out; }",
            "function f { tee \"/tmp/$x/config.toml\"; }",
        ],
    );
}

/// #14108 row 5: operands `xargs` appends, arguments that do not lex, and a
/// variable with more readings than the limit.
#[test]
fn an_unplaceable_write_in_a_body_keeps_its_verdict_14108() {
    let fx = fixture();
    let values: String = (0..80).map(|n| format!("S=v{n}; ")).collect();
    let many = format!("{values}repeat 2 {{ tee \"$S\" }}");
    assert_allowed_as_before(
        &fx,
        &["function f { xargs cp a; }", "function f { cp 'a }", &many],
    );
    // It hides no protected file another body names.
    assert_refused_in_a_body(
        &fx,
        &[
            "function f { xargs cp a; }; function g { tee ~/.trusty-mpm/config.toml; }", // path-literal: allow (guard input)
            "function f { tee \"$1\"; }; function g { tee ~/.trusty-mpm/config.toml; }", // path-literal: allow (guard input)
        ],
    );
}

/// #14108 row 6: by the anchor rule and by the PM Bash rule. Plainly, and on a
/// protected file, the same `sed` is refused.
#[test]
fn an_in_place_sed_in_a_body_keeps_its_verdict_14108() {
    let fx = fixture();
    let command = "function f { sed -i s/a/b/ \"$1\"; }";
    assert_allowed_as_before(&fx, &[command]);
    let before = read_as(Reading::Separators, || evaluate_bash_command(command));
    assert_eq!(before, None, "2.0.0");
    assert_eq!(evaluate_bash_command(command), None);
    assert!(evaluate_bash_command("sed -i s/a/b/ \"$1\"").is_some());
    assert!(evaluate_bash_command("function f { sed -f x.sed \"$1\"; }").is_some());
    assert_refused_in_a_body(
        &fx,
        &["function f { sed -i s/a/b/ ~/.trusty-mpm/config.toml; }"], // path-literal: allow (guard input)
    );
}

/// #14108 row 7: a variable whose value leads elsewhere.
#[test]
fn a_harmless_value_before_a_protected_name_keeps_its_verdict_14108() {
    assert_allowed_as_before(
        &fixture(),
        &["d=/tmp/x; function f { tee \"$d/config.toml\"; }"],
    );
}

/// #14108 rows 8 and 9: a body gives a name a value the guard cannot read, and
/// the write is in that body or after it.
#[test]
fn a_name_rebound_in_a_body_keeps_its_verdict_14108() {
    let fx = fixture();
    assert_allowed_as_before(&fx, &["repeat 2 { HOME=/x; tee ~/a }"]);
    // #13972: an `eval` is code the guard does not read, so a relative write
    // in its loop or after it is refused.
    for command in [
        "d=out.txt; repeat 2 { eval 'read d'; tee \"$d\" }",
        "d=out.txt; repeat 2 { eval 'read d' }; tee \"$d\"",
    ] {
        let reason = bash(&fx, command).unwrap_or_else(|| panic!("allowed: {command}"));
        for part in [
            "(#13972)",
            "starts in the working directory",
            "Use a literal absolute path, or run the write in its own command",
        ] {
            assert!(reason.contains(part), "{command}: no {part:?} in: {reason}");
        }
    }
}

/// #14108: the home holds protected directories and is not one.
#[test]
fn an_unresolved_name_in_the_home_in_a_body_keeps_its_verdict_14108() {
    assert_allowed_as_before(
        &fixture(),
        &["function f { tee ~/$x; }", "function f { rm ~/$x; }"],
    );
}

/// #14108: `${HOME:?}` is the home or no command at all.
#[test]
fn a_required_home_in_a_body_is_the_home_14108() {
    assert_refused_in_a_body(
        &fixture(),
        &["function f { tee ${HOME:?}/.trusty-mpm/config.toml; }"], // path-literal: allow (guard input)
    );
}

/// #14108: an unquoted `do`, `then` or `else` may start a body no one listed.
/// 2.0.0 reads one command in each row, the `echo`, and it writes nothing.
#[test]
fn an_unquoted_write_after_do_then_or_else_is_denied_14108() {
    assert_refused_in_a_body(
        &fixture(),
        &[
            "echo do tee ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
            "echo then tee ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
            "echo else tee ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        ],
    );
}

/// #14108: quoted text starts no body. 2.0.0 reads one command in each row,
/// the `git commit`, and its message is one word.
#[test]
fn a_quoted_do_then_or_else_keeps_its_verdict_14108() {
    assert_allowed_as_before(
        &fixture(),
        &[
            "git commit -m 'fix: do tee ~/.trusty-mpm/config.toml'", // path-literal: allow (guard input)
            "git commit -m 'fix: then rm ~/.trusty-mpm/config.toml'", // path-literal: allow (guard input)
            "git commit -m 'fix: else tee ~/.trusty-mpm/config.toml'", // path-literal: allow (guard input)
            "git commit -m \"fix: do tee ~/.trusty-mpm/config.toml\"", // path-literal: allow (guard input)
            "git commit -m \"it's: then rm ~/.trusty-mpm/config.toml\"", // path-literal: allow (guard input)
            "git commit -m \"fix: else tee ~/.trusty-mpm/config.toml\"", // path-literal: allow (guard input)
        ],
    );
}

/// #14108: 2.0.0 reads the command after each `do`, `then` and `else` here
/// itself, so the verdict is its own: `true` refuses.
#[test]
fn an_ordinary_loop_or_condition_keeps_its_verdict_14108() {
    let fx = fixture();
    for (command, refused) in [
        ("for f in a b; do cp a.txt out/x.txt; done", false),
        ("for f in a b\ndo\ntee out.txt\ndone", false),
        ("if true; then tee out.txt; else rm old.txt; fi", false),
        ("while true; do echo x > out.txt; break; done", false),
        ("if true; then tee \"$1\"; fi", true),
        ("if true; then ls; else tee \"$1\"; fi", true),
        ("while true; do tee \"$1\"; done", true),
        ("for f in a; do tee ~/.trusty-mpm/config.toml; done", true), // path-literal: allow (guard input)
    ] {
        let before = read_as(Reading::Separators, || bash(&fx, command));
        assert_eq!(before.is_some(), refused, "2.0.0: {command}");
        assert_eq!(bash(&fx, command), before, "{command}");
    }
}

/// Bodies in which `@`, a command, takes a brace as an argument.
const ARGUMENT_BODIES: &[&str] = &[
    "function f { @; }; f",
    "function f {\n@\n}\nf",
    "f() { @; }; f",
    "f() { echo a; @; }; f",
    "repeat 2 { @; }",
    "for x (a b) { @; }",
    "for ((i=0;i<2;i++)) { @; }",
    "for x in a; do @; done",
    "while true; do @; done",
    "if true; then @; fi",
    "if true; then echo a; else @; fi",
    "if [[ -n a ]] { @; }",
    "if (( 0 )) { echo a; } else { @; }",
    "if @; then :; fi",
    "if ! @; then :; fi",
    "if { @; }; then :; fi",
    "if (@); then :; fi",
    "if false; then :; elif @; then :; fi",
    "while @; do :; done",
    "until @; do :; done",
    "{ @; }",
    "{ @; } always { echo a; }",
    "{ echo a; } always { @; }",
    "(@)",
    "( { @; } )",
    "trap '@' EXIT",
    "trap '{ @; }' EXIT",
    "trap 'if @; then :; fi' EXIT",
    "f() { g() { @; }; g; }; f",
    "function f { repeat 2 { @; }; }; f",
    "function f { if @; then :; fi; }; f",
    "if { true; } { if @; then :; fi; }",
    "bash -c 'function f { @; }; f'",
    "repeat 2 { bash -c 'function f { @; }; f' }",
    "echo $(function f { @; }; f)",
    "function f { case a in a) @;; esac; }; f",
];

/// The spellings of a brace argument.
const ARGUMENTS: &[&str] = &[
    "}",
    "{",
    "} }",
    "{ {",
    "{ }",
    "} {",
    "}}",
    "{{",
    "a}",
    "a }",
    "}a",
    "{a",
    "\\}",
    "\\{",
    "\"}\"",
    "\"{\"",
    "\"a\"}",
    "$x}",
    "{a,b} }",
    "{} }",
    "{ {} }",
    "2>/dev/null }",
    "} >out.txt",
    "} else",
    "} always",
    "{a}}",
    "}\\\n",
    "\"{\"}",
    "\\{}",
    "${a:-{}}",
    "{x<y}",
];

/// 🔴 REGRESSION (#14108): a brace that is an argument hid the words after it.
#[test]
fn a_brace_argument_hides_no_destination_14108() {
    let fx = fixture();
    let mut allowed = Vec::new();
    for body in ARGUMENT_BODIES {
        for argument in ARGUMENTS {
            for write in [
                "tee % ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
                "cp a.txt % ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
                "rm % ~/.trusty-mpm/config.toml",  // path-literal: allow (guard input)
                "tee % $HOME/.trusty-mpm/config.toml", // path-literal: allow (guard input)
            ] {
                let command = filled(body, &write.replace('%', argument));
                if bash(&fx, &command).is_none() {
                    allowed.push(format!("ALLOWED {command:?}"));
                }
            }
        }
        // A redirection takes the brace as its target. A row a plain name
        // there leaves allowed too is no brace's doing.
        for argument in ["}", "{"] {
            let write = format!("> {argument} tee ~/.trusty-mpm/config.toml"); // path-literal: allow (guard input)
            let command = filled(body, &write);
            let control = filled(body, &write.replacen(argument, "x", 1));
            if bash(&fx, &command).is_none() && bash(&fx, &control).is_some() {
                allowed.push(format!("ALLOWED {command:?}"));
            }
        }
    }
    assert_no_rows("anchor writes the guard allowed", allowed);
}

/// #14108: as above, in a body no scanner models.
#[test]
fn a_brace_argument_in_an_unlisted_form_hides_no_write_14108() {
    let fx = fixture();
    let mut allowed = Vec::new();
    for body in [
        "unless 2 { @; }",
        "unless 2 {\n@\n}",
        "parfor x of y do @; done",
        "guard x else @",
        "if [ 1 ] { @; }",
        "bash -c 'unless 2 { @; }'",
    ] {
        for argument in ["}", "{", "} }", "{ {", "a }", "} {"] {
            let write = format!("tee {argument} ~/.trusty-mpm/config.toml"); // path-literal: allow (guard input)
            let command = filled(body, &write);
            if bash(&fx, &command).is_none() {
                allowed.push(format!("ALLOWED {command:?}"));
            }
        }
    }
    assert_no_rows("anchor writes the guard allowed", allowed);
}

/// #14108: a `case` subject or a `repeat` count may be a brace too.
#[test]
fn a_brace_as_a_head_word_hides_no_destination_14108() {
    let fx = fixture();
    let mut allowed = Vec::new();
    for body in [
        "case % in *) @;; esac",
        "function f { case % in *) @;; esac; }; f",
        "function f { for x in %; do @; done; }; f",
        "function f { [ % ]; @; }; f",
    ] {
        for argument in ["a", "}", "{"] {
            let write = "tee ~/.trusty-mpm/config.toml"; // path-literal: allow (guard input)
            let command = filled(&body.replace('%', argument), write);
            if bash(&fx, &command).is_none() {
                allowed.push(format!("ALLOWED {command:?}"));
            }
        }
    }
    assert_no_rows("anchor writes the guard allowed", allowed);
}

/// #14108: the PM, delete and git rules read past a brace argument as well.
/// A row they allow with a plain name for the brace is not this test's.
#[test]
fn a_brace_argument_hides_no_git_verb_14108() {
    let main = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(main.path().join(".git")).expect("mkdir .git");
    let refused = |rule: &str, command: &str| match rule {
        "discard" => evaluate_main_checkout_destructive_command(command, main.path()).is_some(),
        "commit" => matches!(
            evaluate_main_checkout_commit_command(command, main.path()),
            Some(CommitVerdict::Deny(_))
        ),
        "delete" => evaluate_destructive_delete_command(command, Path::new("/w")).is_some(),
        _ => evaluate_bash_command(command).is_some(),
    };
    let (mut allowed, mut checked) = (Vec::new(), 0);
    for body in ARGUMENT_BODIES {
        for (rule, command) in [
            ("discard", "git -c % reset --hard"),
            ("discard", "git reset % --hard"),
            ("commit", "git -c % commit -am x"),
            ("delete", "rm -rf % /"),
            ("delete", "rm % -rf /"),
            ("pm", "git -c % apply x.patch"),
            ("pm", "sed % -f x.sed a.txt"),
        ] {
            if !refused(rule, &filled(body, &command.replace('%', "x"))) {
                continue;
            }
            for argument in ["}", "{", "a}", "a=}", "}}", "\\{}"] {
                checked += 1;
                let command = filled(body, &command.replace('%', argument));
                if !refused(rule, &command) {
                    allowed.push(format!("ALLOWED {rule} {command:?}"));
                }
            }
        }
    }
    assert!(checked > 500, "{checked}");
    assert_no_rows("commands the rules allowed", allowed);
}

/// The commands of this file's corpus, the braces of each also read as
/// arguments of a write.
fn corpus() -> Vec<String> {
    let inner = [
        "tee ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "tee ~/.trusty-mpm/$x",          // path-literal: allow (guard input)
        "cd ~/.trusty-mpm; tee config.toml", // path-literal: allow (guard input)
        "tee out.txt",
        "tee $x",
        "rm -rf /",
        "git reset --hard",
        "git commit -am x",
        "make all",
        "echo hi",
    ];
    let bodies = BODIES.iter().chain(UNLISTED).chain(ARGUMENT_BODIES);
    let mut all: Vec<String> = bodies
        .flat_map(|body| inner.iter().map(|inner| filled(body, inner)))
        .collect();
    all.extend(ORDINARY.iter().map(|command| (*command).to_string()));
    all
}

/// #14108: a brace read as an argument lifts no refusal of any rule: what a
/// reading before it refuses is refused.
#[test]
fn a_brace_argument_reading_lifts_no_refusal_14108() {
    let fx = fixture();
    let main = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(main.path().join(".git")).expect("mkdir .git");
    let verdicts = |command: &str| {
        [
            bash(&fx, command).is_some(),
            evaluate_bash_command(command).is_some(),
            evaluate_destructive_delete_command(command, Path::new("/w")).is_some(),
            evaluate_main_checkout_destructive_command(command, main.path()).is_some(),
            matches!(
                evaluate_main_checkout_commit_command(command, main.path()),
                Some(CommitVerdict::Deny(_))
            ),
        ]
    };
    let (mut lifted, mut added, mut refused) = (Vec::new(), Vec::new(), 0);
    for command in corpus() {
        let now = verdicts(&command);
        let mut before = [false; 5];
        for reading in [Reading::Separators, Reading::Bodies, Reading::Everything] {
            // Only the trust-anchor rule has the third pass.
            let read = read_as(reading, || verdicts(&command));
            let rules = if reading == Reading::Everything { 1 } else { 5 };
            (0..rules).for_each(|n| before[n] |= read[n]);
        }
        // Only the PM Bash rule and the delete rule read inside `( … )`.
        let groups = read_as(Reading::Groups, || verdicts(&command));
        (1..=2).for_each(|n| before[n] |= groups[n]);
        refused += before.iter().filter(|refused| **refused).count();
        if (0..5).any(|n| before[n] && !now[n]) {
            lifted.push(format!("{command:?}: {before:?} became {now:?}"));
        }
        if now != before {
            added.push(format!("{command:?}: {before:?} became {now:?}"));
        }
    }
    assert!(refused > 500, "the corpus refuses too little: {refused}");
    assert_no_rows("refusals lifted", lifted);
    assert_no_rows("refusals added to commands with no brace argument", added);
}

/// #14108: ordinary braces, alone and in a body, keep their verdict.
#[test]
fn ordinary_braces_in_a_body_keep_their_verdict_14108() {
    let fx = fixture();
    let mut denied = Vec::new();
    for body in [
        "@",
        "function f { @; }; f",
        "repeat 2 { @; }",
        "if @; then :; fi",
    ] {
        for inner in [
            "cp src/{a,b}.rs out/",
            "awk \"{ print }\" f > out.txt",
            "jq \"{a: .b}\" f.json > g.json",
            "find . -name x -exec rm {} \\;",
            "find . -exec grep x {} +",
            "find . | xargs -I{} cp {} out/",
            "echo \"{\\\"a\\\": 1}\" > out.json",
            "printf \"{%s}\\n\" a > out.txt",
            "date +{%s}",
            "echo } > out.txt",
            "echo { a } > out.txt",
            "curl -w %{http_code} http://x.test",
            "tee out-${x}.txt }",
            "git show stash@{0}",
        ] {
            let command = filled(body, inner);
            let before = [Reading::Separators, Reading::Bodies, Reading::Everything]
                .map(|reading| read_as(reading, || bash(&fx, &command)).is_some());
            if bash(&fx, &command).is_some() && before == [false; 3] {
                denied.push(format!("DENIED {command:?}"));
            }
        }
    }
    assert_no_rows("harmless commands newly refused", denied);
}

/// #14108: when two readings of a brace disagree on where a command ends, the
/// stricter one decides. zsh ends the first body of each row at its `}` and
/// reads the file only; the guard refuses it.
#[test]
fn an_undecided_brace_gets_the_stricter_reading_14108() {
    let fx = fixture();
    for command in [
        "if [[ -n a ]] { tee out.txt } else { cat ~/.trusty-mpm/config.toml }", // path-literal: allow (guard input)
        "{ tee out.txt } always { cat ~/.trusty-mpm/config.toml }", // path-literal: allow (guard input)
    ] {
        assert!(bash(&fx, command).is_some(), "{command}");
        // With the separator written, no reading is in doubt.
        let decided = command.replace(" } ", "; } ");
        assert_eq!(bash(&fx, &decided), None, "{decided}");
    }
}

/// #14108: a command with many braces, at the size up to which any command is
/// read again (256 KiB), and nested wrappers stay inside a quarter of one
/// call's work budget.
#[test]
fn many_brace_arguments_stay_in_the_work_budget_14108() {
    use crate::commands::pm_guard_work_budget::{CALL_LIMIT, open, try_spend};
    let large = 256 * 1024;
    let mut nested = "tee } out.txt".to_string();
    for _ in 0..6 {
        let quoted = shlex::try_quote(&nested).expect("no NUL");
        nested = format!("function f {{ bash -c {quoted} }} a; }}; f");
    }
    let mut commands = vec![nested];
    for unit in [
        "} ",
        "{ ",
        "{ } ",
        "}",
        "repeat 2 { cat } a; }; ",
        "if cat { a; then :; fi; ",
    ] {
        let count = (large - 32) / unit.len();
        commands.push(format!("function f {{ cat {}", unit.repeat(count)));
    }
    let limit = CALL_LIMIT / 4;
    for command in commands {
        assert!(command.len() <= large);
        let shown = format!("{:.60} ({} bytes)", command, command.len());
        let judged = std::thread::spawn(move || {
            let fx = fixture();
            open(limit);
            let denied = bash(&fx, &command);
            (denied, try_spend(1))
        });
        let (denied, left) = judged.join().unwrap_or_else(|_| panic!("spent: {shown}"));
        assert_eq!(denied, None, "{shown}");
        assert!(left, "{shown}");
    }
}

/// The verdict of `command` run from working directory `cwd`.
fn bash_in(fx: &Fixture, cwd: &Path, command: &str) -> Option<String> {
    let mut call = payload(fx, "Bash", json!({ "command": command }));
    call["cwd"] = json!(cwd.display().to_string());
    evaluate(&call, &pm_env(fx), MpmConfig::default)
}

/// 🔴 REGRESSION (#14108 input 5): `repeat 2 { tee config.toml; . ./x.sh }`.
/// From the anchor directory the trust-anchor rule refuses it. Criterion 2:
/// the body is walked like a `do`/`done` body, so the #13972 mark goes first
/// in it. The second pass's `tee` runs after the source, and a relative write
/// in a plain directory is refused, where the same two commands in a line,
/// write first, keep their allow.
#[test]
fn a_write_before_a_source_in_a_brace_loop_is_denied_14108() {
    // #14108: input 5 of the issue, the ordering of #13972 inside a brace body.
    let fx = fixture();
    let looped = "repeat 2 { tee config.toml; . ./x.sh }";
    let anchor_dir = fx.anchor.parent().expect("anchor parent");
    let at_anchor = bash_in(&fx, anchor_dir, looped)
        .unwrap_or_else(|| panic!("allowed in the anchor directory: {looped}"));
    assert!(
        at_anchor.starts_with("Trust-anchor write denied"),
        "{looped}: {at_anchor}"
    );
    assert_eq!(bash_in(&fx, &fx.cwd, "tee config.toml; . ./x.sh"), None);
    let in_work = bash_in(&fx, &fx.cwd, looped)
        .unwrap_or_else(|| panic!("allowed in the working directory: {looped}"));
    assert!(in_work.contains("#13972"), "{looped}: {in_work}");
}
