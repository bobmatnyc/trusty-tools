//! The secret rules applied to every command a Bash command's substitutions
//! run (#8756 round 2).
//!
//! Why: `echo "$(pm2 jlist)"`, `` echo `pm2 jlist` `` and
//! `x=$(launchctl print gui/501/x); echo "$x"` ran a process dump that the
//! argv-reading rules never saw: the lexer hands them `"$(pm2 jlist)"` as one
//! word, or `$(pm2` and `jlist)` as two, and neither names `pm2`. The pod rule
//! had the same blind spot.
//! What: [`evaluate_nested_secret_rules`] runs the pod and process dump rules
//! over the command, then over the body of each substitution
//! `pm_guard_bash::command_substitutions` finds, recursively, with the
//! secret-file rule added at every nested level. The substitution scanner is
//! the one the forbidden-verb guard uses, so both decompose the same bodies to
//! the same depth. An unclosed substitution is read from its opener to the end
//! of the text, so one naming a dump fails closed through the rule's own
//! unlexable arm. Past the depth bound the remaining text is flattened and
//! read once, which denies only when it names a dump. Here-document bodies no
//! program runs as code are blanked before the dump rules read argv, so a
//! commit message or PR body naming `pm2 jlist` is text, and a grouping paren
//! becomes a space, so a subshell group `(pm2 jlist)` reads as `pm2 jlist`.
//!
//! #8875: the `gh api` secret-DELETE rule rides the same walk, so a DELETE in
//! a substitution, a subshell group or a here-document run as code is read too.
//!
//! The credential rule (#8596) is NOT re-run on bodies: it follows
//! substitutions itself, and it allows a value captured into a variable or a
//! header (`TOKEN=$(gcloud auth print-access-token)`), which a body read alone
//! would refuse.
//! Test: `refuses_a_process_dump_inside_a_command_substitution`,
//! `refuses_an_unclosed_substitution_that_names_a_dump`,
//! `bounds_nesting_and_still_refuses_a_dump`,
//! `keeps_the_credential_capture_forms_allowed`.

use crate::commands::hook_rewrite::strip_wrapper_prefix;
use crate::commands::pm_guard_bash::{
    MAX_SUBSTITUTION_DEPTH, command_substitutions, evaluate_pod_env_dump_command,
    evaluate_process_env_dump_command, evaluate_quoted_ps_argv, split_shell_segments, tokenize,
    without_inert_heredoc_bodies,
};
use crate::commands::pm_guard_secret_consumers::{
    evaluate_gh_api_secret_delete, evaluate_top_level_gh_api_secret_delete,
};
use crate::commands::pm_guard_secret_read::{
    command_basename, evaluate_secret_file_read_command, inline_program_indices,
};

/// Refuse a pod or process dump anywhere in `command`, or a secret-file read
/// inside one of its substitutions: `Some(reason)` denies.
///
/// Test: `refuses_a_process_dump_inside_a_command_substitution`,
/// `allows_routine_commands_that_carry_a_substitution`.
pub(crate) fn evaluate_nested_secret_rules(command: &str) -> Option<String> {
    evaluate_at(command, 0, true)
}

/// [`evaluate_nested_secret_rules`] without the #8875 secret-DELETE rule: the
/// credential-READ subset a script body is judged by (#8879, ruling 268).
/// That rule reads every pair of rewritten words as a possible `gh api` call,
/// so over a whole shell program (`[ "$A" -eq 0 ]`) it refuses ordinary code.
/// #13531: a body's file refusal from a quoted awk bracket class is
/// released ([`quoted_program_brackets_only`]).
/// Test: `pm_guard_secret_script::tests::the_repo_gate_scripts_allow_8879`,
/// `pm_guard_secret_script::tests::a_bracket_class_in_a_quoted_awk_program_in_a_substitution_allows_13531`.
pub(crate) fn evaluate_nested_secret_read_rules(command: &str) -> Option<String> {
    evaluate_at(command, 0, false)
}

/// [`evaluate_nested_secret_rules`] at substitution depth `depth`.
fn evaluate_at(command: &str, depth: usize, with_delete: bool) -> Option<String> {
    if let Some(reason) = argv_rules(command, depth > 0, with_delete) {
        return Some(reason);
    }
    command_substitutions(command).iter().find_map(|body| {
        if depth + 1 >= MAX_SUBSTITUTION_DEPTH {
            // #8756: too deep to decompose; read what is left once, flattened.
            argv_rules(&flatten(body.text()), true, with_delete)
        } else {
            evaluate_at(body.text(), depth + 1, with_delete)
        }
    })
}

/// The argv-reading rules over one command text; the entry point already ran
/// the secret-file rule on the top-level text, so `with_file_rule` adds it for
/// a body only.
fn argv_rules(command: &str, with_file_rule: bool, with_delete: bool) -> Option<String> {
    let file = with_file_rule
        .then(|| evaluate_secret_file_read_command(command))
        .flatten()
        // #13531: the script-body subset (no DELETE rule) releases a refusal
        // caused only by a bracket class in a quoted awk program.
        .filter(|_| with_delete || !quoted_program_brackets_only(command));
    let live = without_inert_heredoc_bodies(command);
    // #10688: `Popen(('ps','eww'))` loses its opener once ungrouped.
    let quoted_ps = evaluate_quoted_ps_argv(&live);
    let text = ungroup(&live);
    file.or(quoted_ps)
        .or_else(|| evaluate_pod_env_dump_command(&text))
        .or_else(|| evaluate_process_env_dump_command(&text))
        // #8875: a `gh api` DELETE of a secret names no secret-shaped word.
        .or_else(|| {
            with_delete
                .then(|| {
                    // #12361: `with_file_rule` marks a substitution body.
                    if with_file_rule {
                        evaluate_gh_api_secret_delete(&text)
                    } else {
                        evaluate_top_level_gh_api_secret_delete(&text)
                    }
                })
                .flatten()
        })
}

/// The awk family: its quoted program is regex text, never a glob (#13531).
/// Mirrors `AWK_PROGRAMS` in `pm_guard_bash::bash_tokens`, whose `mod.rs`
/// sits at the line cap. sed is left out: GNU sed's `e` command and `s///e`
/// flag hand program text to a shell, which globs it.
const AWK_PROGRAMS: &[&str] = &["awk", "gawk", "nawk", "mawk"];

/// awk program text that runs a shell (`system`, a `|` or `|&` pipe) or reads
/// a file (`getline`, gawk's `@include` and `@load`, a rewritten `ARGV` or
/// `ARGC` operand list, or gawk's `SYMTAB` that rewrites them unnamed)
/// (#13531). gawk's indirect call `@f(…)` is [`gawk_at_name`].
const SHELL_REACH: &[&str] = &[
    "system", "getline", "|", "@include", "@load", "ARGV", "ARGC", "SYMTAB",
];

/// Whether `token` holds a gawk `@name`: a directive or an indirect call
/// such as `@f("…")`, which reaches `system` without naming it (#13531).
fn gawk_at_name(token: &str) -> bool {
    token
        .match_indices('@')
        .any(|(i, _)| token[i + 1..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '_'))
}

/// Whether `body`'s secret-file refusal comes only from bracket classes in a
/// single-quoted awk program.
///
/// Why: #13531 — the file rule read `[-+][0-9A-Za-z.+-]*` in
/// `"$(… | awk '…')"` as a glob that can reach a secret name, and refused
/// `scripts/lib/run_or_cargo.sh`. A single-quoted program is never globbed.
/// What: each awk program token holding `[` or `]` has both turned
/// into `_` in its `'…'` spelling, and the file rule re-reads the rewritten
/// body; true only when something changed and the re-read allows. A body
/// that does not lex, a program that can reach a shell ([`SHELL_REACH`]), and
/// a quoted spelling that also stands for another word all answer false, so
/// the refusal stands.
/// Test: `pm_guard_secret_script::tests::a_bracket_class_in_a_quoted_awk_program_in_a_substitution_allows_13531`,
/// `pm_guard_secret_script::tests::a_secret_file_read_in_a_substitution_still_refuses_13531`,
/// `pm_guard_secret_script::tests::malformed_quoting_around_an_awk_bracket_class_still_refuses_13531`,
/// `pm_guard_secret_script::tests::a_shell_reaching_program_keeps_its_bracket_refusal_13531`,
/// `pm_guard_secret_script::tests::a_gawk_indirect_call_keeps_its_bracket_refusal_13531`,
/// `pm_guard_secret_script::tests::a_gawk_symtab_rewrite_keeps_its_bracket_refusal_13531`,
/// `pm_guard_secret_script::tests::an_unknown_program_with_a_bracket_class_still_refuses_13531`.
fn quoted_program_brackets_only(body: &str) -> bool {
    let (mut programs, mut others) = (Vec::new(), Vec::new());
    for segment in split_shell_segments(body) {
        let Ok(argv) = tokenize(segment.trim()) else {
            return false;
        };
        let regex = strip_wrapper_prefix(&argv)
            .and_then(|start| argv.get(start))
            .is_some_and(|program| AWK_PROGRAMS.contains(&command_basename(program).as_str()));
        let indices = if regex {
            inline_program_indices(&argv)
        } else {
            Vec::new()
        };
        for (i, token) in argv.into_iter().enumerate() {
            if indices.contains(&i) {
                programs.push(token);
            } else {
                others.push(token);
            }
        }
    }
    let mut rewritten = body.to_string();
    for token in programs.iter().filter(|t| t.contains(['[', ']'])) {
        let quoted = format!("'{token}'");
        let count = programs.iter().filter(|t| *t == token).count();
        if token.contains('\'')
            || SHELL_REACH.iter().any(|s| token.contains(*s))
            // #13531: gawk's indirect call reaches a shell unnamed.
            || gawk_at_name(token)
            || others.contains(token)
            || body.matches(quoted.as_str()).count() != count
        {
            return false;
        }
        let neutral = format!("'{}'", token.replace(['[', ']'], "_"));
        rewritten = rewritten.replace(&quoted, &neutral);
    }
    rewritten != body && evaluate_secret_file_read_command(&rewritten).is_none()
}

/// `text` with each grouping paren turned into a space (#8756).
///
/// Why: a subshell `(pm2 jlist)` lexes as `(pm2` and `jlist)`, which name no
/// program. A `(` right after `$`, `<` or `>` opens a substitution, which
/// [`command_substitutions`] reads instead, so it stays; an escaped `\$(x)`
/// therefore stays the literal word `$(x`.
fn ungroup(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev = ' ';
    for c in text.chars() {
        let opens_substitution = c == '(' && matches!(prev, '$' | '<' | '>');
        out.push(if matches!(c, '(' | ')') && !opens_substitution {
            ' '
        } else {
            c
        });
        prev = c;
    }
    out
}

/// `text` with its substitution syntax turned into spaces, so every command
/// word inside it is an ordinary word.
fn flatten(text: &str) -> String {
    text.replace(['$', '(', ')', '`'], " ")
}

#[cfg(test)]
#[path = "pm_guard_secret_nested_tests.rs"]
mod tests;
