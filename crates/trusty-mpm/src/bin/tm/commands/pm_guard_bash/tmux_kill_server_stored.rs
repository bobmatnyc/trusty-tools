//! Text a command stores or sends, and the script it writes and then runs.
//!
//! Why: #14510. A commit message, a PR body or a document that names the kill
//! of the shared tmux server is data, and the signal reader took it for
//! commands. The same here-document written to a file that this call runs is a
//! script, and no file is on disk yet for the script reader to read.
//! What: [`live_text`] is the command without the here-document bodies that go
//! to a [`stores_text`] program and without the quoted messages of `git`, `gh`
//! and `tm`. [`stored_kill`] matches each such body to the file or variable it
//! goes to: when the call runs that one, a kill in the body refuses. Matched by
//! the name, not the folder, so a `cd` in between hides nothing. A body it
//! cannot match is log-only: a copy under another name (`mv`), a pipe
//! (`cat k.sh | sh`), and another script that runs the file.
//! Test: `tests/tm_hook_tmux_kill_server_14510.rs`.

use super::super::super::heredoc::{DataBody, blank_spans, data_bodies};
use super::super::super::heredoc_line::line_reads_as_data;
use super::super::super::shell_lex::QuoteScan;
use super::super::super::substitutions::blank_shell_comments;
use super::script::{TmuxEnv, commands_from_text, shown_kill};
use super::signal::{
    SHELLS, collect_units, command_position, compound_segments, shell_words, signal_kill,
    substitutions,
};
use super::{Miss, ServerEnv};
use crate::commands::hook_rewrite::is_env_assignment;

/// Programs whose message arguments are data.
const SENDERS: &[&str] = &["git", "gh", "tm"];

/// The [`SENDERS`] options that take a message.
const MESSAGE_FLAGS: &[&str] = &[
    "-m",
    "-am",
    "--message",
    "-b",
    "--body",
    "-t",
    "--title",
    "-n",
    "--notes",
];

/// Shell options that take the next word.
const SHELL_VALUE_FLAGS: &[&str] = &["-o", "+o", "-O", "+O", "--rcfile", "--init-file"];

/// `command` without its comments and the text it only stores or sends, and the substitutions
/// the shell runs inside that text.
/// Test: `prose_about_the_kill_is_data` (integration).
pub(super) fn live_text(command: &str) -> (String, Vec<String>) {
    let bodies = stored_bodies(command);
    let spans: Vec<(usize, usize)> = bodies.iter().map(|b| b.span).collect();
    let run = bodies
        .iter()
        .filter(|b| b.expands)
        .flat_map(|b| substitutions(&command[b.span.0..b.span.1]))
        .collect();
    let live = blank_shell_comments(&blank_spans(command, &spans));
    (without_messages(&live), run)
}

/// A kill of the fleet's server in a here-document body `command` stores:
/// [`Miss::fleet`] when the call also runs what it stored, else a log-only
/// one, else `None`.
/// Test: `a_script_the_call_writes_and_runs_is_refused` (integration).
pub(super) fn stored_kill(command: &str, env: &ServerEnv) -> Option<Miss> {
    let bodies = stored_bodies(command);
    if bodies.is_empty() {
        return None;
    }
    let (live, _) = live_text(command);
    let mut units = Vec::new();
    collect_units(&live, 0, &mut units);
    let calls: Vec<Vec<String>> = units
        .iter()
        .flat_map(|unit| compound_segments(unit))
        .map(|segment| shell_words(&segment))
        .collect();
    let run_as = |targets: Vec<String>| {
        targets
            .iter()
            .find_map(|target| calls.iter().find_map(|words| run_word(words, target)))
    };
    let mut soft = None;
    for body in bodies {
        let text = &command[body.span.0..body.span.1];
        let line = &command[body.operator_line.0..body.operator_line.1];
        if let Some(word) = run_as(targets(line)) {
            let caller =
                TmuxEnv::of_shell(&live).enter(TmuxEnv::of_call(&commands_from_text(&live), &word));
            if let Some(why) = shown_kill(text, &commands_from_text(text), caller, env) {
                return Some(Miss::fleet(why));
            }
        }
        let signal = signal_kill(text, env);
        // A group writes its body on a later line (`{ cat <<E … } > k.sh`), and
        // `eval "$x"` runs one kept in a variable. Refused before #14510 too.
        // A body with a file of its own has the exact answer above.
        if let Some(why) = &signal
            && targets(line).is_empty()
            && (run_as(targets(&live)).is_some() || run_as(variables(&live)).is_some())
        {
            return Some(Miss::fleet(why.clone()));
        }
        // The server's own kill command printed to no file stays unlogged.
        let Some(why) = signal.or_else(|| {
            let commands = commands_from_text(text);
            (!targets(line).is_empty())
                .then(|| shown_kill(text, &commands, TmuxEnv::default(), env))
                .flatten()
        }) else {
            continue;
        };
        if !shell_words(line)
            .iter()
            .any(|w| SENDERS.contains(&name(w).as_str()))
        {
            soft.get_or_insert(Miss::soft(why));
        }
    }
    soft
}

/// The here-document bodies of `command` that go to a [`stores_text`] program.
fn stored_bodies(command: &str) -> Vec<DataBody> {
    data_bodies(command)
        .into_iter()
        .filter(|b| stores_text(&command[b.operator_line.0..b.operator_line.1]))
        .collect()
}

/// Whether the program that reads the here-document opened on `line` only
/// stores or sends it (`cat`, `tee`, `git`, `gh`, `tm`), and the program
/// around its `$(…)` does too. `ssh` or `python3` may run it. The commands
/// before it on the line (`cd x &&`) and after it are not asked.
/// Test: `tmux_kill_server_reads_a_message_behind_a_scoped_title_as_data`
/// (integration).
fn stores_text(line: &str) -> bool {
    let line = without_quoted_syntax(line);
    let at = line.find("<<").unwrap_or(line.len());
    let head = compound_segments(&line[..at]).pop().unwrap_or_default();
    let tail = line[at..].split("&&").next().unwrap_or("");
    let tail = tail.split(';').next().unwrap_or("");
    line_reads_as_data(&format!("{head}{tail}"))
}

/// `line` with each `(`, `)`, `;`, `&` and `|` that quotes make plain text
/// replaced by `_`, so `"fix(scope): …"` opens no command (#14510).
///
/// What: a `$(…)` or backtick inside double quotes is code and stays as it
/// is. A line whose quotes this pass cannot place (an ANSI-C `$'…'`, a quote
/// still open at the end) is returned unchanged, so it reads as shell-run.
fn without_quoted_syntax(line: &str) -> String {
    if line.contains("$'") {
        return line.to_string();
    }
    let mut out = String::with_capacity(line.len());
    // The open quotes, and the substitutions and groups, innermost last.
    let mut open: Vec<char> = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        let within = open.last().copied();
        let mut kept = c;
        match c {
            '\'' if within == Some('\'') => drop(open.pop()),
            '(' | ')' | ';' | '&' | '|' if matches!(within, Some('\'' | '"')) => kept = '_',
            _ if within == Some('\'') => {}
            '\\' => {
                out.push(c);
                match chars.next() {
                    Some(next) => kept = next,
                    None => break,
                }
            }
            '$' if chars.peek() == Some(&'(') => {
                out.push(c);
                chars.next();
                kept = '(';
                open.push('(');
            }
            '"' | '`' if within == Some(c) => drop(open.pop()),
            '\'' if within == Some('"') => {}
            '"' | '\'' | '`' | '(' => open.push(c),
            ')' if within == Some('(') => drop(open.pop()),
            _ => {}
        }
        out.push(kept);
    }
    if matches!(open.last(), Some('\'' | '"')) {
        return line.to_string();
    }
    out
}

/// `command` with the single-quoted message values of [`SENDERS`] blanked:
/// the shell runs no substitution in them.
fn without_messages(command: &str) -> String {
    let scan = QuoteScan::new(command);
    if !scan.balanced {
        return command.to_string();
    }
    let mut spans = Vec::new();
    let mut at = 0;
    while at < command.len() {
        if scan.allows_substitution(at) {
            at += 1;
            continue;
        }
        let from = at;
        while at < command.len() && !scan.allows_substitution(at) {
            at += 1;
        }
        let head = &command[..from];
        let flag = head
            .trim_end_matches([' ', '=', '\n', '\\'])
            .rsplit(char::is_whitespace)
            .next();
        if flag.is_some_and(|f| MESSAGE_FLAGS.contains(&f)) && at - from > 2 && is_sender(head) {
            spans.push((from + 1, at - 1));
        }
    }
    blank_spans(command, &spans)
}

/// Whether the last command of `head` runs one of the [`SENDERS`].
fn is_sender(head: &str) -> bool {
    let last = compound_segments(head).pop().unwrap_or_default();
    let words = shell_words(&last);
    let program = words.iter().find(|w| !is_env_assignment(w));
    program.is_some_and(|w| SENDERS.contains(&name(w).as_str()))
}

/// Each variable `text` sets from a substitution, as `$NAME`.
fn variables(text: &str) -> Vec<String> {
    compound_segments(text)
        .iter()
        .flat_map(|segment| shell_words(segment))
        .filter(|word| is_env_assignment(word) && word.contains(['(', '`']))
        .filter_map(|word| word.split_once('=').map(|(name, _)| format!("${name}")))
        .collect()
}

/// The files `text` writes with `>`, `>>` or `tee`.
fn targets(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for segment in compound_segments(text) {
        let words = shell_words(&segment);
        let mut tee = false;
        for (i, word) in words.iter().enumerate() {
            if let Some((_, file)) = word.rsplit_once('>') {
                let next = words.get(i + 1).map_or("", String::as_str);
                out.push(if file.is_empty() { next } else { file }.to_string());
            } else if tee && !word.starts_with(['-', '<']) {
                out.push(word.clone());
            }
            tee |= name(word) == "tee";
        }
    }
    out.retain(|file| !name(file).is_empty() && !file.starts_with('&') && file != "/dev/null");
    out
}

/// The word of the command `words` that runs `target`: its program, or the
/// script a shell, `.`, `source` or `eval` is given.
fn run_word(words: &[String], target: &str) -> Option<String> {
    let wanted = name(target);
    let runs = |i: usize| {
        command_position(words, i)
            || (0..i).any(|j| {
                let program = name(&words[j]);
                (SHELLS.contains(&program.as_str())
                    || [".", "source", "eval"].contains(&program.as_str()))
                    && command_position(words, j)
                    && first_operand(words, j + 1) == Some(i)
            })
    };
    (0..words.len())
        .find(|&i| name(&words[i]) == wanted && runs(i))
        .map(|i| words[i].clone())
}

/// The first word from `at` on that is no shell option, option value or `<`.
fn first_operand(words: &[String], at: usize) -> Option<usize> {
    let mut i = at;
    while let Some(word) = words.get(i) {
        if SHELL_VALUE_FLAGS.contains(&word.as_str()) {
            i += 1;
        } else if word != "<" && !word.starts_with(['-', '+']) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// The last path part of `word`, its quotes, grouping and `${…}` braces off.
fn name(word: &str) -> String {
    let word = word.replace(['{', '}', '"', '\'', '(', ')', ';', '`', '<'], "");
    word.rsplit('/').next().unwrap_or("").to_string()
}
