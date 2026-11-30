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
//! Test: run with `cargo test -p trusty-mpm --bin tm -- --ignored --nocapture
//! replay_recorded_commands_through_the_12231_rule`.

use std::collections::BTreeMap;
use std::path::Path;

use super::rm_targets::delete_verb_targets;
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

/// #12231 replay (criterion B). Dev-only: needs the extracted command file.
#[test]
#[ignore = "dev: 12231 replay"]
fn replay_recorded_commands_through_the_12231_rule() {
    let path = std::env::var("TM_12231_REPLAY").unwrap_or_else(|_| DEFAULT_REPLAY.to_string());
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("read {path}: {e} (run the extraction first)"));
    let env = PathEnv::from_process();
    let (mut judged, mut refused, mut already, mut kept_by_a) = (0, 0, 0, 0);
    let mut shapes: BTreeMap<String, usize> = BTreeMap::new();
    for line in text.lines() {
        let Ok(row) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let command = row["cmd"].as_str().unwrap_or_default();
        let cwd = row["cwd"].as_str().unwrap_or("/");
        let denied_then = row["denied"].as_bool().unwrap_or(false);
        let verdict = delete_verb_targets(command, Path::new(cwd), &env);
        if denied_then {
            already += usize::from(verdict.is_err());
            continue;
        }
        judged += 1;
        match verdict {
            Err(reason) => {
                refused += 1;
                *shapes.entry(shape(&reason)).or_default() += 1;
            }
            Ok(_) => kept_by_a += usize::from(binds_a_literal_variable(command)),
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
}
