//! Delivery proof and the background route of `paste_text` (#14056).
//!
//! Why: cua-driver 0.23.2 posts `press_key` to a background pid, where an app
//! such as TextEdit drops it, and still answers "Pressed v"; a changed window
//! does not prove the text arrived either. So a paste is ok only when its own
//! text is seen in the granted window afterwards, and an app that is not
//! frontmost gets the driver's AX text insert, which needs no focus.
//! What: [`probe`] is the longest non-blank line of the text the paste shows
//! (RTF through [`rtf_text`]). [`sightings`] counts the probe in a
//! `get_window_state` result, in the element values and in the tree apart.
//! `Inner::paste_sightings` reads the granted window and counts;
//! `Inner::paste_observed` re-reads at each [`CONFIRM_POLLS`] delay and is
//! `confirmed` only when either count grew. `Inner::paste_ax` sends the
//! driver's `type_text` (`kAXSelectedText` at the pid's focused element,
//! `delivery_mode: background`). [`unconfirmed`] is the failure reply.
//! Test: `tests/paste.rs` (`unconfirmed_paste_is_not_ok`,
//! `background_plain_paste_uses_the_ax_text_route`).

use serde_json::{Value, json};

use crate::broker::Inner;
use crate::broker_call::CONFIRM_POLLS;
use crate::journal::Outcome;
use crate::launcher::Launcher;
use crate::manifest::LeaseScope;

/// The code of a paste whose text was not seen in the granted window afterwards.
pub const UNCONFIRMED: &str = "paste_unconfirmed";
/// The code of a paste whose window could not be read before it ran.
pub const UNVERIFIABLE: &str = "paste_unverifiable";
/// RTF destination groups that hold no document text.
const SKIPPED_GROUPS: [&str; 7] = [
    "fonttbl",
    "colortbl",
    "stylesheet",
    "info",
    "pict",
    "listtable",
    "listoverridetable",
];

/// The document text of `rtf`, as an app shows it once pasted.
///
/// What: drops control words, `{\*...}` groups and [`SKIPPED_GROUPS`];
/// `\par` and `\line` are newlines, `\tab` a tab, `\'hh` and `\uN` their
/// character, `\\`, `\{` and `\}` the literal. Raw line breaks are ignored.
/// Test: `rtf_paste_restores_a_rich_prior_clipboard`.
pub fn rtf_text(rtf: &str) -> String {
    let mut out = String::new();
    let mut chars = rtf.chars().peekable();
    let (mut depth, mut skip_from, mut group_start) = (0usize, None::<usize>, false);
    while let Some(c) = chars.next() {
        let at_start = std::mem::take(&mut group_start);
        match c {
            '{' => {
                depth += 1;
                group_start = true;
            }
            '}' => {
                if skip_from == Some(depth) {
                    skip_from = None;
                }
                depth = depth.saturating_sub(1);
            }
            '\r' | '\n' => {}
            '\\' => {
                let mut word = String::new();
                while let Some(l) = chars.peek().copied().filter(char::is_ascii_alphabetic) {
                    word.push(l);
                    chars.next();
                }
                if word.is_empty() {
                    let symbol = chars.next();
                    let text = match symbol {
                        Some('*') if at_start => {
                            skip_from.get_or_insert(depth);
                            None
                        }
                        Some('\'') => {
                            let hex: String = chars.by_ref().take(2).collect();
                            u8::from_str_radix(&hex, 16).ok().map(char::from)
                        }
                        Some(s @ ('\\' | '{' | '}')) => Some(s),
                        Some('~') => Some(' '),
                        _ => None,
                    };
                    if let (Some(t), None) = (text, skip_from) {
                        out.push(t);
                    }
                    continue;
                }
                let mut param = String::new();
                if chars.peek() == Some(&'-') {
                    param.push('-');
                    chars.next();
                }
                while let Some(d) = chars.peek().copied().filter(char::is_ascii_digit) {
                    param.push(d);
                    chars.next();
                }
                if chars.peek() == Some(&' ') {
                    chars.next();
                }
                if at_start && SKIPPED_GROUPS.contains(&word.as_str()) {
                    skip_from.get_or_insert(depth);
                }
                if skip_from.is_some() {
                    continue;
                }
                match word.as_str() {
                    "par" | "line" => out.push('\n'),
                    "tab" => out.push('\t'),
                    "u" => {
                        let code = param.parse::<i32>().map(|n| n.rem_euclid(65536));
                        if let Some(ch) = code.ok().and_then(|n| char::from_u32(n as u32)) {
                            out.push(ch);
                        }
                        // The one-character fallback a reader without Unicode shows.
                        if chars.peek().is_some_and(|n| !matches!(n, '\\' | '{' | '}')) {
                            chars.next();
                        }
                    }
                    _ => {}
                }
            }
            _ if skip_from.is_none() => out.push(c),
            _ => {}
        }
    }
    out
}

/// The text a read-back looks for: the longest non-blank line the paste shows.
///
/// `None` when the paste shows no non-blank text, which no read-back can find.
/// Test: `unconfirmed_paste_is_not_ok`.
pub fn probe(text: &str, format: &str) -> Option<String> {
    let shown = if format == "rtf" {
        rtf_text(text)
    } else {
        text.to_owned()
    };
    shown
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .max_by_key(|l| l.chars().count())
        .map(str::to_owned)
}

/// Occurrences of `probe` in a `get_window_state` result: (element values, tree).
///
/// The two are counted apart, since the tree repeats what the elements hold.
/// Test: `unconfirmed_paste_is_not_ok`.
pub fn sightings(snapshot: &Value, probe: &str) -> (usize, usize) {
    let sc = &snapshot["structuredContent"];
    let values = sc["elements"].as_array().map_or(0, |elements| {
        elements
            .iter()
            .filter_map(|e| e["value"].as_str())
            .map(|v| v.matches(probe).count())
            .sum()
    });
    let tree = sc["tree_markdown"]
        .as_str()
        .map_or(0, |t| t.matches(probe).count());
    (values, tree)
}

/// The failure reply of a paste that ran but was not seen to land.
pub fn unconfirmed(reply: &Value, confirmation: Value, window: u64) -> Value {
    let detail = format!(
        "the pasted text was not seen in window {window} after the paste; \
         check with get_window_state before any retry"
    );
    json!({"ok": false, "code": UNCONFIRMED, "error": detail,
        "result": reply["result"].clone(), "confirmation": confirmation})
}

impl<L: Launcher> Inner<L> {
    /// Read the granted window and count `probe` in it; keeps the new snapshot's tokens.
    pub(crate) fn paste_sightings(
        &mut self,
        scope: LeaseScope,
        probe: &str,
    ) -> Result<(usize, usize), String> {
        let args =
            json!({"pid": scope.pid, "window_id": scope.window_id, "include_screenshot": false});
        let snap = self
            .supervisor
            .call("get_window_state", &args)
            .map_err(|e| e.to_string())?;
        let (paths, _) = crate::menu::allowed_paths(&snap);
        let red = crate::redact::redact_reply(&snap);
        self.snaps.insert(
            (scope.pid, scope.window_id),
            (red.tokens, red.fingerprint, paths),
        );
        Ok(sightings(&snap, probe))
    }

    /// The confirmation of a paste: `confirmed` only when `probe` was seen more often than `before`.
    ///
    /// The driver's `effect` is recorded and never counts as proof.
    pub(crate) fn paste_observed(
        &mut self,
        scope: LeaseScope,
        probe: &str,
        before: (usize, usize),
        result: &Value,
    ) -> Value {
        let effect = result
            .pointer("/structuredContent/effect")
            .cloned()
            .unwrap_or(Value::Null);
        for delay in CONFIRM_POLLS {
            std::thread::sleep(delay);
            match self.paste_sightings(scope, probe) {
                Ok(after) if after.0 > before.0 || after.1 > before.1 => {
                    return json!({"confirmed": true, "driver_effect": effect, "method": "text_readback"});
                }
                Ok(_) => {}
                Err(e) => {
                    return json!({"confirmed": false, "driver_effect": effect,
                        "method": "text_readback", "readback_error": e});
                }
            }
        }
        json!({"confirmed": false, "driver_effect": effect, "method": "text_readback"})
    }

    /// Insert plain `text` at the focused element of a background app, without focus.
    ///
    /// The clipboard is not used, so there is nothing to restore.
    pub(crate) fn paste_ax(
        &mut self,
        scope: LeaseScope,
        text: &str,
        probe: &str,
        before: (usize, usize),
    ) -> (Value, Outcome) {
        let args = json!({"pid": scope.pid, "window_id": scope.window_id, "text": text,
            "delivery_mode": "background"});
        let (mut reply, outcome) = self.drive("type_text", &args, scope);
        if reply["ok"] != json!(true) {
            return (reply, outcome);
        }
        let confirmation = self.paste_observed(scope, probe, before, &reply["result"]);
        if confirmation["confirmed"] != json!(true) {
            return (unconfirmed(&reply, confirmation, scope.window_id), outcome);
        }
        reply["confirmation"] = confirmation;
        (reply, outcome)
    }
}
