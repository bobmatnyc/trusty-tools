//! The owner-facing display of a write action (#12453), split out of
//! `approval.rs` to keep it under the SLOC cap.
//!
//! What: [`render`] under the display and escape rules stated in the
//! parent module's doc, and [`pending_block`], how the engine shows it.
//! Test: `super::tests` (`tests/approval_tests.rs`).

use serde_json::Value;

use super::PendingAction;

/// Prefix of every display line that carries part of a multi-line value.
const VALUE_LINE: &str = "| ";

/// Whether `c` can end a line where the owner reads the display.
fn is_break(c: char) -> bool {
    matches!(
        c,
        '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

/// Whether `c` is shown as an escape: a control character (tab and LF are
/// handled by the caller), a line or paragraph separator, a bidi control or a
/// zero-width character, each of which a terminal can act on unseen.
fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061C}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
                | '\u{2028}'
                | '\u{2029}'
        )
}

/// Append `c`, which `rest` follows, under the escape rule in the module doc.
fn push_char(out: &mut String, c: char, rest: &str) {
    if c == '\\' && rest.starts_with("u{") {
        out.push_str("\\u{5c}");
    } else if c != '\t' && c != '\n' && is_hidden(c) {
        out.push_str(&format!("\\u{{{:x}}}", u32::from(c)));
    } else {
        out.push(c);
    }
}

/// Append one field: `key: text` on one line, or, when `text` holds a line
/// break, `key:` and then each line of `text` behind [`VALUE_LINE`]. Every
/// character of `text` is kept in order, hidden ones as escapes; a key other
/// than `[A-Za-z0-9_.-]+` is shown in Rust string-literal form.
fn push_field(out: &mut String, key: &str, text: &str) {
    let plain = !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    if plain {
        out.push_str(key);
    } else {
        // #12453: Debug quoting may leave a bidi or zero-width character raw.
        for c in format!("{key:?}").chars() {
            push_char(out, c, "");
        }
    }
    if !text.contains(is_break) {
        out.push_str(": ");
        for (i, c) in text.char_indices() {
            push_char(out, c, &text[i + c.len_utf8()..]);
        }
        out.push('\n');
        return;
    }
    out.push_str(":\n");
    out.push_str(VALUE_LINE);
    for (i, c) in text.char_indices() {
        let rest = &text[i + c.len_utf8()..];
        match c {
            '\n' => {
                out.push('\n');
                out.push_str(VALUE_LINE);
            }
            // A CR directly before an LF ends no line of its own.
            '\r' if rest.starts_with('\n') => out.push('\r'),
            _ => {
                // #12453: any other break is escaped, then ends the line with LF.
                push_char(out, c, rest);
                if is_break(c) {
                    out.push('\n');
                    out.push_str(VALUE_LINE);
                }
            }
        }
    }
    out.push('\n');
}

/// Payload fields rendered first, in this order, before every other field.
const HEADER_FIELDS: [&str; 4] = ["to", "cc", "bcc", "subject"];

/// The owner-facing text: kind, account, then each payload field, the
/// [`HEADER_FIELDS`] first so no body line sits above the recipients, under
/// the display rule in the module doc.
/// Rendering only: the hash is of the payload, never of this text.
/// Test: `super::tests::a_multi_line_value_cannot_pose_as_another_field`,
/// `super::tests::a_value_holding_the_delimiter_or_nested_json_stays_inside_it`,
/// `super::tests::control_characters_in_a_value_are_shown_as_escapes`,
/// `super::tests::bidi_and_zero_width_characters_are_shown_as_escapes`,
/// `super::tests::a_literal_backslash_u_in_a_value_is_told_apart_from_an_escape`,
/// `super::tests::control_characters_in_nested_json_the_header_and_a_key_are_escaped`,
/// `crate::ask::tests::mail_tests::the_answer_shows_the_stored_pending_action_whatever_the_model_says`.
pub(super) fn render(kind: &str, account: &str, payload: &Value) -> String {
    // #12453: a value's lines are prefixed so none can read as a field line.
    let mut out = String::new();
    push_field(&mut out, "action", kind);
    push_field(&mut out, "account", account);
    match payload {
        Value::Object(map) => {
            // See #12453: recipients and subject above the body.
            let rank = |key: &str| HEADER_FIELDS.iter().position(|h| *h == key);
            let mut fields: Vec<(&String, &Value)> = map.iter().collect();
            fields.sort_by_key(|(key, _)| rank(key).unwrap_or(HEADER_FIELDS.len()));
            for (key, value) in fields {
                match value {
                    Value::String(s) => push_field(&mut out, key, s),
                    other => push_field(&mut out, key, &other.to_string()),
                }
            }
        }
        other => push_field(&mut out, "payload", &other.to_string()),
    }
    out
}

/// The engine's pending-action block: a constant header naming the id, then
/// `action.display` verbatim inside a code fence longer than any backtick
/// run in it, so markdown renders it literally.
/// Test: `crate::ask::tests::mail_tests::the_answer_shows_the_stored_pending_action_whatever_the_model_says`.
pub fn pending_block(action: &PendingAction) -> String {
    let display = &action.display;
    let longest = display.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    let newline = if display.ends_with('\n') { "" } else { "\n" };
    format!(
        "Pending action {id} (reply yes to approve):\n{fence}\n{display}{newline}{fence}",
        id = action.id
    )
}
