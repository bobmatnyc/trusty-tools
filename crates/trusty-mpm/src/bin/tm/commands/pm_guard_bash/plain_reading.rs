//! Every reading of a command a rule must judge.
//!
//! Why: a shell runs one command for many spellings, and a rule reads one of
//! them. Changing what the rules read could lift a refusal, so the plain
//! spelling ([`super::plain_form`]) is judged beside the command as written.
//! What: a hook entry asks its rules through [`judge`], [`judge_payload`] or
//! [`readings`], each of which gives the command as written first and then each
//! other reading. The first refusal wins, so a reading can only add one. While
//! another reading is judged it is in force on this thread, and [`spelled`]
//! puts a string a shell runs (`bash -c`, `eval`, `trap`) in the same form where
//! the rules unpack it.
//! A command that has no plain form has no other reading here: pm-guard refuses
//! it through [`unreadable`], first among its rules. A string inside it that has
//! none is remembered while the rules run ([`met_unread`]) and refused behind
//! them.
//! Test: `plain_reading_tests.rs`, `tests/tm_hook_command_forms_14108.rs`.

use std::borrow::Cow;
use std::cell::Cell;

use serde_json::Value;

use super::body_reading::{self, Reading as Bodies};
use super::plain_form::{Form, plain_form};
use super::plain_words::{has_sign, unquoted};
use super::shell_lex::DASH_C_SHELLS;

thread_local! {
    /// The form the rule running now reads; `None` is the command as written.
    static FORM: Cell<Option<Form>> = const { Cell::new(None) };
    /// A rule met a string for a shell that has no plain form.
    static UNREAD: Cell<bool> = const { Cell::new(false) };
}

/// Puts the previous form back, also when a spent budget unwinds.
#[must_use = "the reading ends when this is dropped"]
pub(crate) struct InForce(Option<Form>);

impl Drop for InForce {
    fn drop(&mut self) {
        FORM.set(self.0);
    }
}

fn enter(form: Option<Form>) -> InForce {
    InForce(FORM.replace(form))
}

/// One reading of a tool call.
pub(crate) struct Reading<'a> {
    form: Option<Form>,
    /// The call, its command in this form.
    pub(crate) payload: Cow<'a, Value>,
}

impl Reading<'_> {
    /// Whether this is the call as the caller wrote it.
    pub(crate) fn is_as_written(&self) -> bool {
        self.form.is_none()
    }

    /// Put this reading in force on this thread. A rule that awaits may hold it:
    /// `main` drives the hook's future on its own thread.
    pub(crate) fn enter(&self) -> InForce {
        enter(self.form)
    }
}

/// The readings of `payload`: as written, then each other one.
/// Test: `a_call_is_read_as_written_first`.
pub(crate) fn readings(payload: &Value) -> Vec<Reading<'_>> {
    let mut found = vec![Reading {
        form: FORM.get(),
        payload: Cow::Borrowed(payload),
    }];
    let bash = payload.get("tool_name").and_then(Value::as_str) == Some("Bash");
    let command = payload.pointer("/tool_input/command");
    if let Some(command) = command.and_then(Value::as_str).filter(|_| bash) {
        found.extend(others(command).into_iter().map(|(form, text)| {
            let mut other = payload.clone();
            if let Some(slot) = other.pointer_mut("/tool_input/command") {
                *slot = Value::String(text);
            }
            Reading {
                form: Some(form),
                payload: Cow::Owned(other),
            }
        }));
    }
    found
}

/// The first answer of `rule` over the [`readings`] of `payload`.
pub(crate) fn judge_payload<R>(
    payload: &Value,
    mut rule: impl FnMut(&Value) -> Option<R>,
) -> Option<R> {
    readings(payload).iter().find_map(|reading| {
        let _on = reading.enter();
        rule(&reading.payload)
    })
}

/// The first answer of `rule` over the readings of `command`.
pub(crate) fn judge<R>(command: &str, mut rule: impl FnMut(&str) -> Option<R>) -> Option<R> {
    rule(command).or_else(|| judge_others(command, rule))
}

/// [`judge`] without the command as written.
pub(crate) fn judge_others<R>(command: &str, mut rule: impl FnMut(&str) -> Option<R>) -> Option<R> {
    others(command).into_iter().find_map(|(form, text)| {
        let _on = enter(Some(form));
        rule(&text)
    })
}

/// The other readings of `command`; none while one of them is judged.
///
/// [`super::plain_form::Unread`] gives none, so the caller's verdict on the
/// command as written stands. pm-guard refuses such a command ([`unreadable`]).
fn others(command: &str) -> Vec<(Form, String)> {
    if FORM.get().is_some() {
        return Vec::new();
    }
    let _text = crate::commands::pm_guard_text_clock::stretch();
    let inside = differs_inside(command);
    let mut found: Vec<(Form, String)> = Vec::new();
    for form in forms(command) {
        let text = match plain_form(command, *form) {
            Ok(Some(text)) => text,
            Ok(None) if inside => command.to_owned(),
            Ok(None) => continue,
            Err(_) => return Vec::new(),
        };
        if inside || found.iter().all(|(_, seen)| *seen != text) {
            found.push((*form, text));
        }
    }
    found
}

/// The forms `command` may differ in.
fn forms(command: &str) -> &'static [Form] {
    if command.contains("coproc") || unquoted(command).contains("coproc") {
        &[Form::Plain, Form::Named]
    } else {
        &[Form::Plain]
    }
}

/// Whether a string in `command` that a shell runs may have another form than
/// it is written in. In doubt `true`, which costs a second reading.
///
/// What: a sign of another form ([`has_sign`]) beside a word that hands a
/// string to a shell. Without a quote only `eval` joins one from its words.
/// Test: `a_string_a_shell_runs_is_read_again`,
/// `the_words_of_eval_are_read_again_without_a_quote`.
fn differs_inside(command: &str) -> bool {
    if command.contains("$'") {
        return true;
    }
    if !has_sign(command) {
        return false;
    }
    crate::commands::pm_guard_work_budget::spend(command.len());
    let quoted = command.contains(['\'', '"', '\\']);
    unquoted(command)
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| {
            word == "eval"
                || quoted && (matches!(word, "trap" | "flock") || DASH_C_SHELLS.contains(&word))
        })
}

/// `string`, which `carrier` hands to a shell, in the form in force. A string
/// with no plain form stays as it is and is remembered ([`met_unread`]).
///
/// `xargs` and `env -S` split their words without a shell.
/// Test: `a_string_a_shell_runs_is_read_again`.
pub(crate) fn spelled(carrier: &str, string: String) -> String {
    let shell = !matches!(carrier, "xargs" | "env" | "genv");
    let Some(form) = FORM.get().filter(|_| shell) else {
        return string;
    };
    match plain_form(&string, form) {
        Ok(Some(plain)) => plain,
        Ok(None) => string,
        Err(_) => {
            // An unnamed carrier is a search in text, and the readings that cut
            // at everything may cut a string short.
            let cut = matches!(
                body_reading::current(),
                Bodies::Everything | Bodies::UnreadOperands
            );
            if !carrier.is_empty() && !cut {
                UNREAD.set(true);
            }
            string
        }
    }
}

/// Whether a rule met a string with no plain form since the last call.
/// Test: `a_string_with_no_plain_form_is_remembered`.
pub(crate) fn met_unread() -> bool {
    UNREAD.replace(false)
}

/// Why pm-guard refuses a command with no plain form.
pub(crate) const UNREADABLE_REASON: &str = "this command holds text the guard cannot read to its end: a \
     quote, `$(`, backtick, `${`, `[[`, `case` or `(` that does not close, an unusual \
     here-document delimiter, or very deep nesting. The guard cannot tell which programs would \
     run. Close it, put each redirection behind its command, or write the command as several \
     calls.";

/// Whether `command` may hide a program from the rules and has no plain form.
/// Without a sign of another form ([`has_sign`]) its plain form is the command
/// itself.
/// Test: `a_command_with_no_plain_form_is_unreadable`.
pub(super) fn unreadable(command: &str) -> bool {
    forms(command)
        .iter()
        .any(|form| plain_form(command, *form).is_err())
}

#[cfg(test)]
#[path = "plain_reading_tests.rs"]
mod tests;
