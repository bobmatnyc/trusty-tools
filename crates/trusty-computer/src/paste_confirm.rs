//! Delivery proof and the background route of `paste_text` (#14056).
//!
//! Why: cua-driver 0.23.2 posts `press_key` to a background pid, where an app
//! such as TextEdit drops it, and still answers "Pressed v"; a changed window,
//! or a short text found somewhere in it, does not prove the paste arrived.
//! So a paste is ok only when one element's value is its old value with one
//! span replaced by the whole pasted text, and an app that is not frontmost
//! gets the driver's AX text insert, which needs no focus.
//! What: [`expected`] is the text the paste shows (RTF through [`rtf_text`]),
//! line breaks normalized. [`element_values`] maps the element values of a
//! redacted `get_window_state` result (menu bar removed) by `element_index`;
//! a result without a structured part or element list is `None`, which the
//! paste refuses `paste_unverifiable`. [`landed`] is the replace-one-span test.
//! `Inner::paste_values` reads the granted window through `drive`;
//! `Inner::paste_observed` re-reads at each [`CONFIRM_POLLS`] delay.
//! `Inner::paste_ax` sends the driver's `type_text` (`kAXSelectedText` at the
//! pid's focused element, `delivery_mode: background`). [`unconfirmed`] is
//! the failure reply.
//! Test: `tests/paste.rs` (`unconfirmed_paste_is_not_ok`,
//! `background_plain_paste_uses_the_ax_text_route`, `rtf_text_reads_what_textedit_writes`).

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::broker::Inner;
use crate::broker_call::CONFIRM_POLLS;
use crate::journal::Outcome;
use crate::launcher::Launcher;
use crate::manifest::LeaseScope;

/// The code of a paste whose text was not seen in the granted window afterwards.
pub const UNCONFIRMED: &str = "paste_unconfirmed";
/// The code of a paste whose window could not be read, or read without elements.
pub const UNVERIFIABLE: &str = "paste_unverifiable";
/// Element values of one window read, by `element_index`.
pub type Values = BTreeMap<i64, String>;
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
/// Windows-1252 bytes 0x80..=0x9F; an unassigned byte keeps its C1 code.
const CP1252_HIGH: [u16; 32] = [
    0x20AC, 0x81, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039,
    0x0152, 0x8D, 0x017D, 0x8F, 0x90, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014,
    0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x9D, 0x017E, 0x0178,
];

/// The character of a Windows-1252 byte.
fn cp1252(byte: u8) -> char {
    let code = match byte {
        0x80..=0x9F => u32::from(CP1252_HIGH[usize::from(byte - 0x80)]),
        b => u32::from(b),
    };
    char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER)
}

/// The document text of `rtf`, as an app shows it once pasted.
///
/// What: drops control words, `{\*...}` groups and [`SKIPPED_GROUPS`];
/// `\par`, `\line` and a backslash before a line break are newlines, `\tab`
/// a tab, `\'hh` its Windows-1252 character, `\uN` its character (surrogate
/// pairs joined) followed by `\ucN` skipped fallback characters (default 1,
/// scoped per group); `\\`, `\{` and `\}` are the literal. Raw line breaks
/// are ignored.
/// Test: `rtf_text_reads_what_textedit_writes`.
pub fn rtf_text(rtf: &str) -> String {
    let mut out = String::new();
    let mut chars = rtf.chars().peekable();
    let (mut skip_from, mut group_start) = (None::<usize>, false);
    // The `\ucN` of each open group; the last is the current one.
    let mut uc: Vec<usize> = vec![1];
    let (mut fallback, mut high) = (0usize, None::<u32>);
    while let Some(c) = chars.next() {
        let at_start = std::mem::take(&mut group_start);
        match c {
            '{' => {
                uc.push(uc.last().copied().unwrap_or(1));
                group_start = true;
                fallback = 0;
            }
            '}' => {
                if skip_from == Some(uc.len() - 1) {
                    skip_from = None;
                }
                if uc.len() > 1 {
                    uc.pop();
                }
                fallback = 0;
            }
            '\r' | '\n' => {}
            '\\' => {
                let mut word = String::new();
                while let Some(l) = chars.peek().copied().filter(char::is_ascii_alphabetic) {
                    word.push(l);
                    chars.next();
                }
                if word.is_empty() {
                    let text = match chars.next() {
                        Some('*') if at_start => {
                            skip_from.get_or_insert(uc.len() - 1);
                            None
                        }
                        Some('\'') => {
                            let hex: String = chars.by_ref().take(2).collect();
                            u8::from_str_radix(&hex, 16).ok().map(cp1252)
                        }
                        Some(s @ ('\\' | '{' | '}')) => Some(s),
                        Some('~') => Some(' '),
                        Some('\n' | '\r') => Some('\n'),
                        _ => None,
                    };
                    match text {
                        Some(_) if fallback > 0 => fallback -= 1,
                        Some(t) if skip_from.is_none() => out.push(t),
                        _ => {}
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
                fallback = 0;
                if at_start && SKIPPED_GROUPS.contains(&word.as_str()) {
                    skip_from.get_or_insert(uc.len() - 1);
                }
                if skip_from.is_some() {
                    continue;
                }
                let n = param.parse::<i32>().ok();
                match word.as_str() {
                    "par" | "line" => out.push('\n'),
                    "tab" => out.push('\t'),
                    "uc" => {
                        if let (Some(n), Some(cur)) = (n, uc.last_mut()) {
                            *cur = usize::try_from(n).unwrap_or(0);
                        }
                    }
                    "u" => {
                        let unit = n.map_or(0, |n| n.rem_euclid(65536) as u32);
                        match (unit, high.take()) {
                            (0xD800..=0xDBFF, _) => high = Some(unit),
                            (0xDC00..=0xDFFF, Some(h)) => {
                                let code = 0x10000 + ((h - 0xD800) << 10) + (unit - 0xDC00);
                                out.extend(char::from_u32(code));
                            }
                            (u, _) => out.extend(char::from_u32(u)),
                        }
                        fallback = uc.last().copied().unwrap_or(1);
                    }
                    _ => {}
                }
            }
            _ if fallback > 0 => fallback -= 1,
            _ if skip_from.is_none() => out.push(c),
            _ => {}
        }
    }
    out
}

/// `text` with `\r\n` and `\r` read as `\n`, as AX values report line breaks.
fn normalized(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// The whole text a paste of `text` in `format` shows; `None` when blank.
/// Test: `unconfirmed_paste_is_not_ok`.
pub fn expected(text: &str, format: &str) -> Option<String> {
    let shown = if format == "rtf" {
        rtf_text(text)
    } else {
        text.to_owned()
    };
    let shown = normalized(&shown);
    (!shown.trim().is_empty()).then_some(shown)
}

/// The element values of a redacted window read; `None` without a structured
/// part or an element list. Elements without an integer index or a string value are left out.
/// Test: `paste_refuses_a_window_read_without_elements`.
pub fn element_values(redacted: &Value) -> Option<Values> {
    let elements = redacted
        .pointer("/structuredContent/elements")?
        .as_array()?;
    Some(
        elements
            .iter()
            .filter_map(|e| {
                Some((
                    e["element_index"].as_i64()?,
                    normalized(e["value"].as_str()?),
                ))
            })
            .collect(),
    )
}

/// True when `after` is `before` with one span (maybe empty) replaced by all of `text`.
/// Test: `unconfirmed_paste_is_not_ok`.
pub fn replaced_one_span(before: &str, after: &str, text: &str) -> bool {
    if after == before || after.len() < text.len() {
        return false;
    }
    (0..=after.len() - text.len()).any(|p| {
        after.is_char_boundary(p)
            && after[p..].starts_with(text)
            && p + (after.len() - p - text.len()) <= before.len()
            && before.starts_with(&after[..p])
            && before.ends_with(&after[p + text.len()..])
    })
}

/// True when some element kept its index and took `text` as [`replaced_one_span`] says.
pub fn landed(before: &Values, after: &Values, text: &str) -> bool {
    after.iter().any(|(i, value)| {
        before
            .get(i)
            .is_some_and(|old| replaced_one_span(old, value, text))
    })
}

/// The failure reply of a paste that ran but was not seen to land.
///
/// A read-back that failed or had no elements answers [`UNVERIFIABLE`].
pub fn unconfirmed(reply: &Value, confirmation: Value, window: u64) -> Value {
    let (code, detail) = if confirmation.get("readback_error").is_some() {
        (
            UNVERIFIABLE,
            format!("window {window} could not be read after the paste"),
        )
    } else {
        (
            UNCONFIRMED,
            format!("the pasted text was not seen in window {window} after the paste"),
        )
    };
    let detail = format!("{detail}; check with get_window_state before any retry");
    json!({"ok": false, "code": code, "error": detail,
        "result": reply["result"].clone(), "confirmation": confirmation})
}

impl<L: Launcher> Inner<L> {
    /// Read the granted window through `drive` and return its element values.
    ///
    /// The values come from the redacted result; the new snapshot's tokens replace the old.
    pub(crate) fn paste_values(&mut self, scope: LeaseScope) -> Result<Values, String> {
        let args =
            json!({"pid": scope.pid, "window_id": scope.window_id, "include_screenshot": false});
        let (reply, _) = self.drive("get_window_state", &args, scope);
        if reply["ok"] != json!(true) {
            return Err(reply["error"].as_str().unwrap_or("read failed").to_owned());
        }
        let snap = &reply["result"];
        if snap["isError"] == json!(true) {
            return Err("the driver refused the window read".into());
        }
        let (paths, _) = crate::menu::allowed_paths(snap);
        let red = crate::redact::redact_reply(snap);
        // `strip_menu_bar` adds an empty list where none was, so check the raw read.
        let values = snap
            .pointer("/structuredContent/elements")
            .and_then(Value::as_array)
            .and_then(|_| element_values(&red.result))
            .ok_or("the window read has no structured element list")?;
        self.snaps.insert(
            (scope.pid, scope.window_id),
            (red.tokens, red.fingerprint, paths),
        );
        Ok(values)
    }

    /// The confirmation of a paste: `confirmed` only when the text [`landed`].
    ///
    /// The driver's `effect` is recorded and never counts as proof.
    pub(crate) fn paste_observed(
        &mut self,
        scope: LeaseScope,
        text: &str,
        before: &Values,
        result: &Value,
    ) -> Value {
        let effect = result
            .pointer("/structuredContent/effect")
            .cloned()
            .unwrap_or(Value::Null);
        for delay in CONFIRM_POLLS {
            std::thread::sleep(delay);
            match self.paste_values(scope) {
                Ok(after) if landed(before, &after, text) => {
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
        shown: &str,
        before: &Values,
    ) -> (Value, Outcome) {
        // #14056: the window may have changed since the route read; check it again.
        if let Err(reply) = self.paste_front_window(scope) {
            return (reply, Outcome::Known);
        }
        // #14056: the driver does not report the focused element's window; the check above is the bound.
        let args = json!({"pid": scope.pid, "window_id": scope.window_id, "text": text,
            "delivery_mode": "background"});
        let (mut reply, outcome) = self.drive("type_text", &args, scope);
        if reply["ok"] != json!(true) {
            return (reply, outcome);
        }
        let confirmation = self.paste_observed(scope, shown, before, &reply["result"]);
        if confirmation["confirmed"] != json!(true) {
            return (unconfirmed(&reply, confirmation, scope.window_id), outcome);
        }
        reply["confirmation"] = confirmation;
        (reply, outcome)
    }
}
