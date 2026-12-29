//! Dev-only replay of recorded Bash commands through the #12231 rule.
//!
//! Why: the guard's shadow log records neither command text nor allowed
//! commands, so the cost of a new refusal can only be measured against
//! commands extracted from session transcripts. The data never enters the
//! repository; this harness reads it at runtime from a path outside it.
//! What: reads JSON lines `{"cmd", "cwd", "denied"}` from `$TM_12231_REPLAY`
//! (default `/tmp/12231-replay/commands.jsonl`), runs each command that was
//! not denied when it ran through [`delete_verb_targets`], and prints how many
//! the rule now refuses, the most common refusal shapes with every name and
//! path redacted, and how many allowed commands bind a recursive-delete
//! variable from a same-command literal (criterion A).
//! #14188: an absent file skips the replay and says so. Any other fault in the
//! file fails it, and so does a result [`wrong_result`] can tell is wrong.
//! Test: `only_an_absent_replay_file_skips_14188`,
//! `a_wrong_rule_result_fails_the_replay_14188`. Run the replay with
//! `cargo test -p trusty-mpm --bin tm -- --ignored --nocapture
//! replay_recorded_commands_through_the_12231_rule`.

use std::collections::BTreeMap;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use super::rm_targets::delete_verb_targets;
use super::vars::ENV_NAMES;
use crate::commands::pm_guard_bash::PathEnv;

/// Where the extracted commands live unless `$TM_12231_REPLAY` names a file.
const DEFAULT_REPLAY: &str = "/tmp/12231-replay/commands.jsonl";

/// The expansion a refusal quotes, with every name replaced by `w`.
fn shape(reason: &str) -> String {
    let expansion = reason
        .split("unresolved shell expansion `")
        .nth(1)
        .and_then(|rest| rest.split("`.").next())
        .unwrap_or("?");
    let mut out = String::new();
    let mut in_name = false;
    for c in expansion.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            if !in_name {
                out.push('w');
            }
            in_name = true;
        } else {
            out.push(c);
            in_name = false;
        }
    }
    out
}

/// Whether `command` reads a variable it also assigns from something other
/// than `mktemp` — the shape criterion (A) keeps allowed. An approximation.
fn binds_a_literal_variable(command: &str) -> bool {
    command.match_indices('$').any(|(at, _)| {
        let name: String = command[at + 1..]
            .trim_start_matches('{')
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        !name.is_empty()
            && command.contains(&format!("{name}="))
            && !command.contains(&format!("{name}=$(mktemp"))
            && !command.contains(&format!("{name}=\"$(mktemp"))
    })
}

/// One recorded command: its text, its directory, and whether the guard denied
/// it when it ran.
#[derive(Debug, serde::Deserialize)]
struct Recorded {
    cmd: String,
    cwd: PathBuf,
    denied: bool,
}

/// The recorded commands in `path`; `Ok(None)` only when the file is absent.
///
/// What (#14188): `Err` for a file that cannot be read, holds no command, or
/// has a line that is not a full [`Recorded`] row. The message names the line
/// and never quotes it, since the data stays out of every log.
/// Test: `only_an_absent_replay_file_skips_14188`.
fn read_recorded(path: &Path) -> Result<Option<Vec<Recorded>>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    let mut rows = Vec::new();
    for (at, line) in text.lines().enumerate() {
        let row = serde_json::from_str(line).map_err(|e| {
            let (line, kind) = (at + 1, e.classify());
            format!("{} line {line} is not a row: {kind:?}", path.display())
        })?;
        rows.push(row);
    }
    if rows.is_empty() {
        return Err(format!("{} holds no command", path.display()));
    }
    Ok(Some(rows))
}

/// The directory the `cd` walk judges from once it holds too many candidates
/// (`OVERFLOW_DIR` in `main_checkout/cd_tracking.rs`); a refusal quotes it.
const TOO_MANY_CDS: &str = "`$TM_PM_GUARD_CD_CANDIDATES_OVERFLOW`";

/// Whether `command` is only `rm -rf "$name"` of a variable nothing binds,
/// which the rule must refuse from every directory.
fn is_a_bare_unresolved_delete(command: &str) -> bool {
    let Some(argv) = shlex::split(command) else {
        return false;
    };
    let [verb, flags, target] = argv.as_slice() else {
        return false;
    };
    let Some(name) = target.strip_prefix('$') else {
        return false;
    };
    verb == "rm"
        && ["-rf", "-fr", "-r"].contains(&flags.as_str())
        && !command.trim().contains('\n')
        && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !ENV_NAMES.contains(&name)
}

/// Why the rule's result for `row` is surely wrong; `None` when it is right or
/// this check cannot tell.
///
/// Why (#14188): a row records no expected result, because a new refusal is
/// what the replay counts. These two shapes are decided by the text alone.
/// What: a refusal with no `$`, backtick or `~` in the command or its
/// directory, since the rule refuses only an expansion, unless it quotes
/// [`TOO_MANY_CDS`], the one expansion the guard adds itself; and an allowed
/// [`is_a_bare_unresolved_delete`]. `refusal` is the rule's reason, if any.
/// Test: `a_wrong_rule_result_fails_the_replay_14188`.
fn wrong_result(row: &Recorded, refusal: Option<&str>) -> Option<&'static str> {
    let expands = |text: &str| text.contains(['$', '`', '~']);
    if refusal.is_some_and(|reason| !reason.contains(TOO_MANY_CDS))
        && !expands(&row.cmd)
        && !expands(&row.cwd.to_string_lossy())
    {
        return Some("refused, but it holds no expansion");
    }
    if refusal.is_none() && is_a_bare_unresolved_delete(&row.cmd) {
        return Some("allowed, but it deletes an unresolved variable's path");
    }
    None
}

/// Judge every row with `rule` and print the counts; `Err` names the line of
/// each wrong result.
/// Test: `a_wrong_rule_result_fails_the_replay_14188`.
fn replay(
    rows: &[Recorded],
    rule: impl Fn(&str, &Path) -> Result<Vec<PathBuf>, String>,
) -> Result<(), String> {
    let (mut judged, mut refused, mut already, mut kept_by_a) = (0, 0, 0, 0);
    let mut shapes: BTreeMap<String, usize> = BTreeMap::new();
    let mut wrong = Vec::new();
    for (at, row) in rows.iter().enumerate() {
        let verdict = rule(&row.cmd, &row.cwd);
        if let Some(why) = wrong_result(row, verdict.as_ref().err().map(String::as_str)) {
            wrong.push(format!("line {}: {why}", at + 1));
        }
        if row.denied {
            already += usize::from(verdict.is_err());
            continue;
        }
        judged += 1;
        match verdict {
            Err(reason) => {
                refused += 1;
                *shapes.entry(shape(&reason)).or_default() += 1;
            }
            Ok(_) => kept_by_a += usize::from(binds_a_literal_variable(&row.cmd)),
        }
    }
    let mut top: Vec<(String, usize)> = shapes.into_iter().collect();
    top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    println!("judged (allowed when run): {judged}");
    println!("would refuse now: {refused}");
    println!("refused now, already denied when run: {already}");
    println!(
        "allowed, reading a same-command assigned variable (criterion A, approx.): {kept_by_a}"
    );
    for (shape, count) in top.iter().take(5) {
        println!("{count:5}  `{shape}`");
    }
    if wrong.is_empty() {
        return Ok(());
    }
    Err(format!(
        "{} wrong rule results:\n{}",
        wrong.len(),
        wrong.join("\n")
    ))
}

/// #12231 replay (criterion B). Dev-only: skips without the extracted file.
#[test]
#[ignore = "dev: 12231 replay"]
fn replay_recorded_commands_through_the_12231_rule() {
    let path = std::env::var("TM_12231_REPLAY").unwrap_or_else(|_| DEFAULT_REPLAY.to_string());
    let Some(rows) = read_recorded(Path::new(&path)).unwrap_or_else(|e| panic!("{e}")) else {
        // Straight to stderr: libtest hides a passing test's `eprintln!`.
        let _ = writeln!(
            std::io::stderr(),
            "SKIPPED replay_recorded_commands_through_the_12231_rule: {path} is missing \
             (run the extraction first)"
        );
        return;
    };
    let env = PathEnv::from_process();
    replay(&rows, |command, cwd| {
        delete_verb_targets(command, cwd, &env)
    })
    .unwrap_or_else(|e| panic!("{e}"));
}

/// #14188: only an absent file skips. An unreadable, empty or malformed one is
/// an error; before the fix an empty or malformed file passed.
#[test]
fn only_an_absent_replay_file_skips_14188() {
    let dir = tempfile::tempdir().expect("tempdir");
    let absent = read_recorded(&dir.path().join("absent.jsonl")).expect("absent is no error");
    assert!(absent.is_none());

    // A directory cannot be read as a file, for root too.
    assert!(read_recorded(dir.path()).is_err(), "unreadable");

    let file = dir.path().join("commands.jsonl");
    let good = r#"{"cmd":"ls","cwd":"/","denied":false}"#;
    for (text, what) in [
        (String::new(), "empty"),
        ("\n".to_string(), "a blank line"),
        ("not json\n".to_string(), "not JSON"),
        (format!("{good}\n{{\"cmd\":\"ls\"}}\n"), "a partial row"),
    ] {
        std::fs::write(&file, text).expect("write");
        assert!(read_recorded(&file).is_err(), "{what}");
    }
    std::fs::write(&file, format!("{good}\n{good}\n")).expect("write");
    let rows = read_recorded(&file).expect("a good file reads");
    assert_eq!(rows.map(|rows| rows.len()), Some(2), "every row is kept");
}

/// #14188: the replay passes with the real rule and fails when a rule allows
/// what it must refuse or refuses what it must allow. Before the fix no result
/// could fail it.
#[test]
fn a_wrong_rule_result_fails_the_replay_14188() {
    let row = |cmd: &str, denied| Recorded {
        cmd: cmd.to_string(),
        cwd: PathBuf::from("/srv/project"),
        denied,
    };
    let rows = [
        row(r#"rm -rf "$w""#, false),
        row(r#"rm -rf "$w""#, true),
        row("rm -rf build", false),
        row(r#"rm "$f""#, false),
        row(r#"d=build; rm -rf "$d""#, false),
        // Each `cd` may fail, so four of them pass the candidate limit.
        row("cd a; cd b; cd c; cd d; rm -rf build", false),
    ];
    let env = PathEnv::from_process();
    let overflow = delete_verb_targets(&rows[5].cmd, &rows[5].cwd, &env);
    assert!(
        overflow.as_ref().is_err_and(|r| r.contains(TOO_MANY_CDS)),
        "{overflow:?}"
    );
    replay(&rows, |command, cwd| {
        delete_verb_targets(command, cwd, &env)
    })
    .expect("the real rule");

    let allows_all = replay(&rows, |_, _| Ok(Vec::new())).expect_err("allows a bare delete");
    assert!(allows_all.contains("line 1: allowed"), "{allows_all}");
    assert!(allows_all.contains("line 2: allowed"), "{allows_all}");
    let refuses_all = replay(&rows, |_, _| Err("no".into())).expect_err("refuses a plain path");
    assert!(refuses_all.contains("line 3: refused"), "{refuses_all}");
    // Without the overflow in its reason, the same refusal is wrong.
    assert!(refuses_all.contains("line 6: refused"), "{refuses_all}");
    assert!(refuses_all.starts_with("2 wrong"), "{refuses_all}");
}
