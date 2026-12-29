//! The `prompt` command: the guard's UserPromptSubmit hook (#13886).
//!
//! Why: `current.json` is the only thing that limits a secondary user's turn.
//! When it cannot be written, the turn must not run.
//! What: [`prompt`] runs [`on_prompt`] and prints its context. A guarded
//! prompt, one with the marker or one that takes the staged request, is
//! answered with a `decision: block` document on every failure, and so is a
//! prompt whose sender is not certain while no limits are live. The script
//! never blocked; for any other prompt that is unchanged: one stderr line,
//! exit 0.
//! Test: `tests/secondary_marked_limits.rs`, the `prompt-*` goldens.

use super::cli::{NO_USERS_DIR, Options, ReadStdin, hook_json, now, users_dir};
use super::intake::on_prompt;
use super::{fsio, sender};
use crate::pyjson_load::PyValue;
use crate::pyval::dumps;
use crate::writers::{Outcome, no_checkout, outcome};

/// The UserPromptSubmit document that stops the prompt, and a newline.
fn block(why: &str, stderr: String) -> Outcome {
    let reason = format!("secondary-guard: a secondary user's prompt is blocked: {why}");
    let doc = PyValue::Dict(vec![
        ("decision".into(), PyValue::Str("block".into())),
        ("reason".into(), PyValue::Str(reason)),
    ]);
    outcome(format!("{}\n", dumps(&doc, None, true)), stderr, 0)
}

/// Why: see the module doc.
/// What: the context as `additionalContext`, nothing, or the block document.
/// Exit is always 0. An input that holds no prompt text is blocked when its
/// bytes hold the marker.
/// Test: `a_marked_prompt_whose_limits_cannot_be_written_is_blocked`,
/// `a_marked_prompt_with_no_users_directory_is_blocked`,
/// `an_unreadable_marked_prompt_is_blocked`,
/// `an_uncertain_prompt_whose_limits_cannot_be_written_is_blocked`.
pub(super) fn prompt(stdin: ReadStdin<'_>, opts: &Options) -> Outcome {
    // #13879: unreadable stdin is no prompt text.
    let input = stdin().unwrap_or_default();
    let text = sender::prompt_of(&input);
    if text.is_none() && sender::marked_raw(&input) {
        return block("the hook input holds no readable prompt", String::new());
    }
    let marked = text.as_deref().is_some_and(sender::marked);
    let Some(d) = users_dir(opts) else {
        let stderr = no_checkout("secondary-guard prompt", "").stderr;
        return if marked {
            block(NO_USERS_DIR, stderr)
        } else {
            outcome(String::new(), stderr, 0)
        };
    };
    match now(opts).and_then(|t| on_prompt(&d, text.as_deref(), t)) {
        Ok(ctx) if ctx.is_empty() => outcome(String::new(), String::new(), 0),
        Ok(ctx) => outcome(
            hook_json("UserPromptSubmit", "additionalContext", &ctx),
            String::new(),
            0,
        ),
        Err(e) => {
            let stderr = format!("secondary-guard prompt: {}\n", e.repr);
            let staged = d.join(sender::STAGED);
            // A request still staged for this prompt was not promoted. #13886: a
            // record that says nothing certain needs limits, and there are none.
            let unlimited = || match sender::takes(&staged, text.as_deref()) {
                Some(own) => own,
                None => fsio::exists(&staged) && !fsio::exists(&d.join(sender::LIVE)),
            };
            if marked || unlimited() {
                block(&e.text, stderr)
            } else {
                outcome(String::new(), stderr, 0)
            }
        }
    }
}
