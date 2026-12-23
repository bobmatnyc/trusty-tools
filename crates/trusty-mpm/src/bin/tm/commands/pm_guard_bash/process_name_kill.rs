//! The by-name process kill floor of `tm hook --pm-guard` (#12199).
//!
//! Why: on 2026-12-01 an apex-companion subagent ran `pkill -x make`, which
//! ended another session's code-intelligence gate (PR 7107). A kill by
//! program name reaches every session's process of that name on a shared
//! host. Owner ruling 12-02: guards fail permissive and close only observed
//! gaps, so this rule covers that incident shape and nothing broader.
//! What: [`evaluate_name_kill`] reads each `pkill`/`killall` word in command
//! position, with the units, segments and wrappers of the tmux signal floor
//! (`tmux_kill_server_signal.rs`). Refused: a `pkill` that matches a name or
//! pattern (`pkill -x make`, `pkill make`, `pkill -f 'cargo test'`), and a
//! `killall <name>`. Allowed: `kill` of a pid or process group, a `pkill`
//! scoped to a recorded pid or group (`-F`, `-g`, `-P`, `-s` and their long
//! forms), and `pkill -f` whose every `|` alternative is an absolute path
//! under the session's own temp dir: a system temp root with a path
//! component equal to the hook payload's `session_id`. A here-document body
//! handed to a program other than a shell is data, not command words.
//! Residual (// See #12199): a pattern held in a variable or substitution is
//! not judged, a kill word outside command position is not read, and
//! `kill $(pgrep <name>)` is a pid kill to this rule.
//! Test: `process_name_kill_tests.rs`.

use std::path::{Component, Path};

use super::super::super::heredoc::{blank_spans, data_bodies};
use super::signal::{
    STOPS, collect_units, compound_segments, runs_kill, shell_words, substitutions,
};

/// The rule name recorded with a by-name kill deny (#12199).
pub(crate) const PROCESS_NAME_KILL_RULE: &str = "process-name-kill";

/// `pkill` short flags that scope the match to a recorded pid or group.
const SCOPE_FLAGS: &str = "FgPs";

/// `pkill` short flags that take a value but do not scope to own processes.
const VALUE_FLAGS: &str = "GuUtMNcj";

/// `pkill` long options that scope the match to a recorded pid or group.
const SCOPE_LONG: &[&str] = &["pidfile", "pgroup", "parent", "session"];

/// `pkill` long options that take the next word as their value.
const VALUE_LONG: &[&str] = &["signal", "euid", "uid", "group", "terminal", "ns", "nslist"];

/// Why `command` kills processes by name, or `None`.
///
/// Why: see the module doc (#12199).
/// What: every `pkill`/`killall` in command position in `command`, its
/// substitutions and `eval`/`-c` strings, judged on its own operands;
/// `session_id` places the session's own temp dir. #12199: a here-document
/// body handed to a program other than a shell is data and is not read; only
/// the `$(…)` and backtick spans of an unquoted-delimiter body, which the
/// shell runs, are.
/// Test: `the_logged_incident_command_is_refused`,
/// `bare_name_kills_are_refused`, `own_pid_group_and_temp_path_kills_are_allowed`,
/// `a_kill_quoted_in_a_heredoc_body_is_data_12199`.
pub(crate) fn evaluate_name_kill(command: &str, session_id: Option<&str>) -> Option<String> {
    let bodies = data_bodies(command);
    let spans: Vec<(usize, usize)> = bodies.iter().map(|b| b.span).collect();
    let mut units = Vec::new();
    collect_units(&blank_spans(command, &spans), 0, &mut units);
    // #12199: an unquoted delimiter still runs the body's substitutions.
    for body in bodies.iter().filter(|b| b.expands) {
        for inner in substitutions(&command[body.span.0..body.span.1]) {
            collect_units(&inner, 1, &mut units);
        }
    }
    units.iter().find_map(|unit| {
        compound_segments(unit).iter().find_map(|segment| {
            let words = shell_words(segment);
            (0..words.len()).find_map(|i| {
                let program = runs_kill(&words, i)?;
                let args: Vec<&str> = words[i + 1..]
                    .iter()
                    .map(String::as_str)
                    .take_while(|w| !STOPS.contains(w) && *w != "\\;")
                    .collect();
                match program {
                    "pkill" => judge_pkill(&args, session_id),
                    "killall" => judge_killall(&args),
                    _ => None,
                }
            })
        })
    })
}

/// Why a `pkill` with `args` matches by name, or `None` when it is scoped.
fn judge_pkill(args: &[&str], session_id: Option<&str>) -> Option<String> {
    let (mut full, mut operands_only) = (false, false);
    let mut patterns = Vec::new();
    let mut iter = args.iter();
    while let Some(&arg) = iter.next() {
        if operands_only || !arg.starts_with('-') || arg == "-" {
            patterns.push(arg);
            continue;
        }
        if arg == "--" {
            operands_only = true;
        } else if let Some(long) = arg.strip_prefix("--") {
            let name = long.split('=').next().unwrap_or(long);
            if SCOPE_LONG.contains(&name) {
                return None;
            }
            full |= name == "full";
            if !long.contains('=') && VALUE_LONG.contains(&name) {
                iter.next();
            }
        } else if !is_signal(&arg[1..]) {
            let cluster = &arg[1..];
            for (k, c) in cluster.char_indices() {
                if SCOPE_FLAGS.contains(c) {
                    return None;
                }
                full |= c == 'f';
                if VALUE_FLAGS.contains(c) {
                    if k + c.len_utf8() == cluster.len() {
                        iter.next();
                    }
                    break;
                }
            }
        }
    }
    patterns
        .iter()
        .any(|p| !unexpanded(p) && !(full && own_temp_path(p, session_id)))
        .then(|| refusal(&format!("pkill {}", args.join(" "))))
}

/// Why a `killall` with `args` matches by name, or `None` when it names none.
fn judge_killall(args: &[&str]) -> Option<String> {
    let mut iter = args.iter();
    while let Some(&arg) = iter.next() {
        if arg == "--" {
            return iter
                .any(|a| !unexpanded(a))
                .then(|| refusal(&format!("killall {}", args.join(" "))));
        }
        if let Some(flag) = arg.strip_prefix('-').filter(|f| !f.is_empty()) {
            // `-u <user>` / `-t <tty>` select by owner or terminal, not name.
            if matches!(flag, "u" | "t") {
                iter.next();
            }
            continue;
        }
        if !unexpanded(arg) {
            return Some(refusal(&format!("killall {}", args.join(" "))));
        }
    }
    None
}

/// Whether a `-<word>` is a signal (`-9`, `-KILL`, `-SIGTERM`), not flags.
fn is_signal(word: &str) -> bool {
    let digits = !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit());
    let named = word.len() >= 2
        && word
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
    digits || named
}

/// Whether `pattern` holds a variable or substitution the guard cannot read.
fn unexpanded(pattern: &str) -> bool {
    pattern.contains('$') || pattern.contains('`')
}

/// Whether every `|` alternative of `pattern` is an absolute path under this
/// session's own temp dir (#12199).
fn own_temp_path(pattern: &str, session_id: Option<&str>) -> bool {
    let Some(session) = session_id.filter(|s| !s.is_empty()) else {
        return false;
    };
    pattern.split('|').all(|alternative| {
        let path = Path::new(alternative.trim_start_matches('^'));
        path.is_absolute()
            && !path.components().any(|c| c == Component::ParentDir)
            && path.components().any(|c| c.as_os_str() == session)
            && crate::commands::pm_guard_bash::io_islands::is_under_system_temp(path)
    })
}

/// The refusal for `shape`, naming the safe alternative.
fn refusal(shape: &str) -> String {
    format!(
        "`{shape}` kills every process that matches the name, including another \
         session's build, test or wait, not only the processes you started (#12199). \
         Kill by the pid you recorded when you started the process: `kill <pid>`, \
         `kill -- -<pgid>` or `pkill -g <pgid>`; or `pkill -f` an absolute path under \
         this session's own temp dir"
    )
}

#[cfg(test)]
#[path = "process_name_kill_tests.rs"]
mod tests;
