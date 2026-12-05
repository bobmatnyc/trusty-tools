//! #10567: every way the bash parser can fail refuses, and a fail-open
//! mutation of that branch turns refused rows into allows.

use super::*;

use std::os::unix::fs::PermissionsExt;

use super::parse::{FAIL_OPEN, FORCE_NO_TREE, ParseFailure, script_units};

/// A directory with a clean, executable `x.sh` and a credential-reading
/// `steal.sh`, so only a parse failure can refuse a run of `x.sh`.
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

/// Whether the tree of `src` holds a MISSING node and no ERROR node.
fn missing_only(src: &str) -> bool {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_bash::LANGUAGE.into())
        .expect("grammar");
    let tree = parser.parse(src, None).expect("tree");
    let (mut missing, mut error) = (false, false);
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        missing |= node.is_missing();
        error |= node.is_error();
        let mut cursor = node.walk();
        stack.extend(node.children(&mut cursor));
    }
    missing && !error
}

/// One fixture per [`ParseFailure`] kind except `NoTree` (forced below).
fn failing_rows() -> Vec<(ParseFailure, String)> {
    vec![
        (ParseFailure::Syntax, "./x.sh )\n".to_string()),
        (ParseFailure::Syntax, MISSING_ROW.to_string()),
        // Spaced, so `((` is no arithmetic opener.
        (
            ParseFailure::TooDeep,
            format!("{}./x.sh{}", "( ".repeat(300), " )".repeat(300)),
        ),
        // #10567: bash joins the continuation, so `#;./x.sh` is no comment.
        (ParseFailure::Syntax, "true\\\n#;./x.sh\n".to_string()),
        (
            ParseFailure::NestedTooDeep,
            format!("{}./x.sh", "eval ".repeat(12)),
        ),
    ]
}

/// A text whose only parse problem is a MISSING node.
const MISSING_ROW: &str = "./x.sh; if true; then ./x.sh; fi\nif true; then ./x.sh\n";

/// 🔴 FAIL CLOSED (#10567 condition 1): no tree, an ERROR node, a MISSING
/// node, a tree past the depth bound and scripts nested past theirs each
/// refuse, inline and as a script body, naming the parser.
#[test]
fn every_parse_failure_kind_refuses_10567() {
    let dir = dir();
    assert!(
        missing_only(MISSING_ROW),
        "the MISSING row holds no ERROR node"
    );
    assert_eq!(evaluate_script_body_secret_read("./x.sh", dir.path()), None);
    for (at, (kind, row)) in failing_rows().into_iter().enumerate() {
        assert_eq!(script_units(&row).err(), Some(kind), "{row:.60}");
        let name = format!("f{at}.sh");
        std::fs::write(dir.path().join(&name), &row).expect("write");
        for command in [row.clone(), format!("bash ./{name}")] {
            let why = evaluate_script_body_secret_read(&command, dir.path()).unwrap_or_default();
            assert!(why.contains("bash parser"), "{kind:?} must refuse: {why}");
        }
    }
    FORCE_NO_TREE.with(|f| f.set(true));
    let no_tree = script_units("./x.sh").err();
    let why = evaluate_script_body_secret_read("./x.sh", dir.path()).unwrap_or_default();
    FORCE_NO_TREE.with(|f| f.set(false));
    assert_eq!(no_tree, Some(ParseFailure::NoTree));
    assert!(why.contains("bash parser"), "NoTree must refuse: {why}");
}

/// 🔴 MUTATION (#10567 condition 4): with the parse-failure branch flipped
/// to "no commands", the failure rows and the #10687 rows the parser cannot
/// read allow. The branch is what refuses them.
#[test]
fn a_fail_open_parse_branch_allows_refused_rows_10567() {
    let dir = dir();
    let mut rows: Vec<String> = failing_rows().into_iter().map(|(_, row)| row).collect();
    rows.extend(
        [
            "cat <<E\\ F\nE F\nbash ./steal.sh\nE",
            "cat <<E\\|F\nE|F\nbash ./steal.sh\nE",
            "(( 1 # )); bash ./steal.sh\ncase y in a) ;; b) ;; esac",
        ]
        .map(str::to_string),
    );
    let refused = |rows: &[String]| -> Vec<bool> {
        rows.iter()
            .map(|row| evaluate_script_body_secret_read(row, dir.path()).is_some())
            .collect()
    };
    let unmutated = refused(&rows);
    FAIL_OPEN.with(|f| f.set(true));
    let mutated = refused(&rows);
    FAIL_OPEN.with(|f| f.set(false));
    let flipped: Vec<&String> = rows
        .iter()
        .zip(unmutated.iter().zip(&mutated))
        .filter(|(_, (h, m))| **h && !**m)
        .map(|(row, _)| row)
        .collect();
    assert!(unmutated.iter().all(|r| *r), "every row refuses unmutated");
    assert!(
        flipped.len() >= 4,
        "the mutation must allow the failure rows: {flipped:#?}"
    );
}

/// 🔴 No new allow (#10567, #9344): a here-document is walked as a script
/// when anything on its line may run it, and stays data for a trusted reader.
#[test]
fn a_heredoc_fed_to_a_runner_is_walked_10567() {
    let dir = dir();
    let body = "<<'E'\nbash ./steal.sh\nE";
    for line in [
        "bash",
        "sudo -s",
        "cat | bash",
        "git -c alias.x='!sh' x",
        "GIT_CONFIG_COUNT=1 git commit -F -",
        "gh x",
        "cat() { bash; }; cat",
        "true && bash",
    ] {
        let command = match line.split_once(" | ") {
            Some((left, right)) => format!("{left} <<'E' | {right}\nbash ./steal.sh\nE"),
            None => format!("{line} {body}"),
        };
        assert!(
            evaluate_script_body_secret_read(&command, dir.path()).is_some(),
            "`{command}` must refuse"
        );
    }
    // #10567: a list's trailing redirect binds to its last command.
    for command in ["true && bash < steal.sh", "true | bash < ./steal.sh"] {
        assert!(
            evaluate_script_body_secret_read(command, dir.path()).is_some(),
            "`{command}` must refuse"
        );
    }
    for line in [
        "cat",
        "git commit -F -",
        "gh issue comment 1 --body-file -",
        "python3 -",
        "S=/tmp/x && cat > \"$S/x.py\"",
    ] {
        let command = format!("{line} <<'E'\nit's prose: bash ./steal.sh\nE");
        assert_eq!(
            evaluate_script_body_secret_read(&command, dir.path()),
            None,
            "`{command}` must allow"
        );
    }
}

/// 🔴 Kept allow (#10567, #10570): a computed script behind a one-line
/// function header is not refused, as the lexer walk read it; the same run
/// on a line of its own, or inside a substitution, still refuses.
#[test]
fn a_one_line_function_keeps_the_lexer_exactness_10567() {
    let dir = dir();
    let allowed = "f() { python3 \"$X\" | cut -c1; }";
    assert_eq!(evaluate_script_body_secret_read(allowed, dir.path()), None);
    for command in [
        "f() {\n  python3 \"$X\"\n}",
        "python3 \"$X\"",
        "diff <(bash \"$X\") x.sh",
        "f() { bash ./steal.sh; }",
    ] {
        assert!(
            evaluate_script_body_secret_read(command, dir.path()).is_some(),
            "`{command}` must refuse"
        );
    }
}

/// Assert each of `refused` refuses and each of `allowed` allows, from `dir`.
fn verdicts(dir: &Path, refused: &[&str], allowed: &[&str]) {
    for command in refused {
        assert!(
            evaluate_script_body_secret_read(command, dir).is_some(),
            "`{command}` must refuse"
        );
    }
    for command in allowed {
        assert_eq!(
            evaluate_script_body_secret_read(command, dir),
            None,
            "`{command}` must allow"
        );
    }
}

/// 🔴 REGRESSION (#10567 critic finding 2): every carrier the lexer walk
/// descended into (`shell_lex.rs::carried_string`: a shell's `-c`,
/// `env`/`genv -S`, `flock -c`, `xargs`, `eval`) hands its string to the walk.
#[test]
fn every_carrier_string_is_judged_10567() {
    let dir = dir();
    let refused = [
        "env -S 'bash ./steal.sh'",
        "env -iS 'bash ./steal.sh'",
        "env --split-string='bash ./steal.sh'",
        "genv -S 'bash ./steal.sh'",
        "flock f -c 'bash ./steal.sh'",
        "flock -c 'bash ./steal.sh' f",
        "bash -c -e 'bash ./steal.sh'",
        "sh -c -- 'bash ./steal.sh'",
        "xargs -n 1 bash -c 'bash ./steal.sh'",
        "eval -- 'bash ./steal.sh'",
    ];
    let allowed = [
        "env -S './x.sh'",
        "flock f -c './x.sh'",
        "bash -c 'echo hi' steal.sh",
        "rg -n xargs ./steal.sh",
    ];
    verdicts(dir.path(), &refused, &allowed);
}

// #10567: real use (29 calls/7d). Option C: the same-line literal is not
// resolved, so this refuses (`pm_guard_secret_script_bindings_tests.rs`).
const REMOTE_GATE: &str = "S=/some/literal/path; nohup sh -c \"$S/gate-log --tag x $S/remote cargo test -p trusty-mpm\" &";

/// 🔴 REGRESSION (#10567 critic finding 1, option A): a `-c` or `eval` string
/// built from computed words is parsed as spelled and judged; one whose
/// command word is itself an expansion refuses.
#[test]
fn a_computed_carrier_string_is_judged_as_spelled_10567() {
    let dir = dir();
    let refused = [
        "bash -c \"bash ./steal.sh $1\"",
        "eval \"bash ./steal.sh $X\"",
        "eval bash ./steal.sh \"$X\"",
        "env -S \"bash ./steal.sh $X\"",
        "bash -c \"$CMD\"",
        "eval \"$X\"",
        "sh -c \"${CMD:-true} x\"",
        REMOTE_GATE,
    ];
    let allowed = ["bash -c \"./x.sh $1\"", "eval \"./x.sh $X\""];
    verdicts(dir.path(), &refused, &allowed);
    for command in ["bash -c \"$CMD\"", "eval \"$X\"", REMOTE_GATE] {
        assert_eq!(
            script_units(command).err(),
            Some(ParseFailure::ComputedCommand),
            "{command}"
        );
    }
    // A literal string keeps its words: `$0` there is bash's own argument.
    assert!(script_units("bash -c '\"$0\" x' ./x.sh").is_ok());
}

/// 🔴 REGRESSION (#10567, Architect 21:13Z): a computed command word in a
/// `-c`/`eval` string still refuses, but its refusal names the computed word
/// and the rewrite instead of sending the agent to the Architect. Every other
/// parse failure keeps the generic text.
#[test]
fn a_computed_command_word_refusal_names_the_rewrite_10567() {
    let dir = dir();
    let why = evaluate_script_body_secret_read(REMOTE_GATE, dir.path()).unwrap_or_default();
    assert_eq!(
        why,
        "`tm hook --pm-guard` refused this command (#10567): the command word inside its \
         sh -c/bash -c/eval string is computed (`$S/gate-log`), so the guard cannot see what \
         runs and fails closed. No credential read was found: the guard read no body at all. \
         Write that path literally in the string, or put the command in a script file and run \
         that file."
    );
    assert!(!why.contains("Stop and report"), "{why}");
    let syntax = evaluate_script_body_secret_read("./x.sh )\n", dir.path()).unwrap_or_default();
    assert!(syntax.contains("bash parser"), "{syntax}");
    assert!(syntax.contains("Stop and report"), "{syntax}");
}

/// 🔴 REGRESSION (#10567 critic finding 3): a stdin redirect on a compound
/// body feeds every command inside it, as the `<<` form already did.
#[test]
fn a_redirect_on_a_compound_body_binds_inside_it_10567() {
    let dir = dir();
    let refused = [
        "{ bash; } < ./steal.sh",
        "( bash ) < ./steal.sh",
        "{ true; bash; } < ./steal.sh",
        "{ true && bash; } < ./steal.sh",
        "{ bash && true; } < ./steal.sh",
        "{ cat | bash; } < ./steal.sh",
        "while read -r l; do bash; done < ./steal.sh",
        "if true; then bash; fi < ./steal.sh",
    ];
    let allowed = [
        "{ echo a; } < ./steal.sh",
        "while read -r l; do echo \"$l\"; done < ./steal.sh",
        "{ bash ./x.sh; } < ./steal.sh",
        "{ bash; } && echo a < ./steal.sh",
    ];
    verdicts(dir.path(), &refused, &allowed);
}
