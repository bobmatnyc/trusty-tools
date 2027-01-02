//! Formatted paste with clipboard restore (#13165).
//!
//! Why: typing rich text key by key is slow and loses its formatting, and a
//! paste must not leave the agent's text, which may be a grant-scoped secret,
//! on the user's clipboard. cua-driver 0.23.2 has no paste tool, and its
//! `clipboard_write` stays DENY and outside the bounded manifest, so the
//! broker composes the paste from parts it already owns: the
//! [`Pasteboard`](crate::clipboard::Pasteboard) seam and the driver's
//! `press_key`, which the manifest ceiling already names.
//! What: [`PASTE_TOOL`] is a broker tool behind its own grant flag
//! [`GRANT_FLAG`], with a FILTER row checked by [`paste_args`]: exactly `pid`,
//! `window_id`, `text` and an optional `format` (`plain` or `rtf`). RTF text
//! must start with the RTF header and plain text must not start with an RTF or
//! EPS header, since `pbcopy` reads those headers as the type; RTF that
//! embeds, links or runs content ([`ACTIVE_RTF_WORDS`]) is refused. `Inner::paste`
//! reads the clipboard's type list and refuses `paste_prior_not_text` unless
//! every type is in [`TEXT_TYPES`] (a file, an image, HTML or any other type
//! could not be written back); a failed or unparsable list read refuses
//! `clipboard_error`. It reads the prior clipboard (RTF first), writes the text,
//! checks the granted window is the app's front window (else
//! `paste_window_not_front`), sends `cmd+v`, confirms by read-back, waits
//! [`RESTORE_SETTLE`] and writes the prior clipboard back. The restore runs on
//! every path after the prior read, failed write, refused window and failed key
//! included; a failed restore clears the clipboard and answers
//! `clipboard_restore_failed`. A prior clipboard that cannot be read, is over
//! [`MAX_BYTES`], is not UTF-8 or is empty refuses the paste before anything
//! is written. The audit records byte counts, never text.
//! #14056: before the clipboard is touched, `Inner::paste_route` reads the
//! window list once: the granted window must be its app's front window, and
//! an app that is not frontmost takes plain text through the driver's AX
//! insert (`crate::paste_confirm`, no clipboard, no focus change) and refuses
//! RTF ([`RTF_NOT_FRONTMOST`]); a `cmd+v` whose app lost the front just
//! before the key refuses [`APP_NOT_FRONTMOST`]. Every paste is ok only when
//! one element's value took the whole text (`crate::paste_confirm`); else it
//! answers `paste_unconfirmed` (`paste_unverifiable` when the window read
//! failed or had no elements), the prior clipboard restored.
//! Limits: the key goes to the element with focus inside the granted window,
//! whichever it is; an app that reads the clipboard after the settle pastes
//! the restored prior content instead.
//! Test: `tests/paste.rs`.

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::broker::Inner;
use crate::clipboard::MAX_BYTES;
use crate::journal::Outcome;
use crate::launcher::Launcher;
use crate::manifest::LeaseScope;
use crate::paste_confirm;
use crate::policy::{PolicyError, Scope};
use crate::window_order::WindowRecord;

/// Paste text into the focused element of the granted window.
pub const PASTE_TOOL: &str = "paste_text";
/// The grant name that admits [`PASTE_TOOL`].
pub const GRANT_FLAG: &str = "clipboard_paste";
/// The two formats a paste takes.
pub const FORMATS: [&str; 2] = ["plain", "rtf"];
/// How long the app gets to read the clipboard before the prior one returns.
pub const RESTORE_SETTLE: Duration = Duration::from_millis(250);
/// The header `pbcopy` reads as Rich Text Format.
const RTF_HEADER: &str = "{\\rtf";
/// The header `pbcopy` reads as Encapsulated PostScript.
const EPS_HEADER: &str = "%!PS";
/// Clipboard types the restore writes back whole: plain text and RTF, with
/// their legacy names. Any other type, `dyn.` aliases included, refuses (#13165).
pub const TEXT_TYPES: [&str; 8] = [
    "public.utf8-plain-text",
    "public.utf16-plain-text",
    "public.utf16-external-plain-text",
    "public.plain-text",
    "public.rtf",
    "NSStringPboardType",
    "NSRTFPboardType",
    "com.apple.traditional-mac-plain-text",
];
/// The code of a paste whose granted window is not its app's front window.
pub const NOT_FRONT: &str = "paste_window_not_front";
/// The code of an RTF paste into an app that is not frontmost (#14056).
pub const RTF_NOT_FRONTMOST: &str = "paste_rtf_app_not_frontmost";
/// The code of a `cmd+v` whose app stopped being frontmost before the key (#14056).
pub const APP_NOT_FRONTMOST: &str = "paste_app_not_frontmost";
/// RTF control words that embed, link or run other content: fields
/// (`HYPERLINK`, `INCLUDEPICTURE`, `INCLUDETEXT`, DDE), OLE objects and their
/// data, and form-field data. A paste carrying one is refused (#13165).
pub const ACTIVE_RTF_WORDS: [&str; 18] = [
    "field",
    "fldinst",
    "fldrslt",
    "object",
    "objdata",
    "objemb",
    "objlink",
    "objautlink",
    "objclass",
    "objupdate",
    "datafield",
    "datastore",
    "objocx",
    "template",
    // Drawing objects: shape groups carry pictures and properties.
    "shp",
    "shpinst",
    "sp",
    "sn",
];

/// The first [`ACTIVE_RTF_WORDS`] control word in `text`, lowercased.
///
/// What: scans RTF control words (`\` then letters); `\\`, `\{` and `\}`
/// are escapes, not words. Matching is exact and ignores case.
/// Test: `paste_args_are_checked_before_the_clipboard_is_touched`.
fn active_rtf_word(text: &str) -> Option<String> {
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            continue;
        }
        let mut word = String::new();
        while let Some(l) = chars.peek().copied().filter(char::is_ascii_alphabetic) {
            word.push(l.to_ascii_lowercase());
            chars.next();
        }
        if word.is_empty() {
            // `\\`, `\{`, `\}` or a control symbol: skip the escaped character.
            chars.next();
        } else if ACTIVE_RTF_WORDS.contains(&word.as_str()) {
            return Some(word);
        }
    }
    None
}

fn bad(code: &'static str, detail: impl Into<String>) -> PolicyError {
    PolicyError {
        code,
        detail: detail.into(),
    }
}

/// FILTER check of [`PASTE_TOOL`].
///
/// Why: the pinned driver does not enforce its schema, so the broker checks
/// every key and value itself and refuses anything else.
/// What: refuses a key outside `pid`, `window_id`, `text`, `format`
/// (`paste_arg`), no integer `window_id` (`window_required`), no non-empty
/// string `text` (`paste_text_required`), text over [`MAX_BYTES`]
/// (`clipboard_too_large`), a format outside [`FORMATS`] (`paste_format`),
/// text whose header names another type than its format
/// (`paste_format_mismatch`), and RTF carrying an [`ACTIVE_RTF_WORDS`] control
/// word (`paste_rtf_active`).
/// Test: `paste_args_are_checked_before_the_clipboard_is_touched`.
pub fn paste_args(args: &Map<String, Value>, _: &Scope) -> Result<(), PolicyError> {
    let allowed = ["pid", "window_id", "text", "format"];
    if let Some(extra) = args.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(bad("paste_arg", format!("{extra} is not allowed")));
    }
    if !args.get("window_id").is_some_and(Value::is_u64) {
        return Err(bad(
            "window_required",
            "a paste must name an integer window_id",
        ));
    }
    let text = match args.get("text").and_then(Value::as_str) {
        Some(t) if !t.is_empty() => t,
        _ => {
            return Err(bad(
                "paste_text_required",
                "a paste must name a non-empty string text",
            ));
        }
    };
    if text.len() > MAX_BYTES {
        return Err(bad(
            "clipboard_too_large",
            format!("text is {} bytes; the cap is {MAX_BYTES}", text.len()),
        ));
    }
    let format = match args.get("format") {
        None => "plain",
        Some(v) => v
            .as_str()
            .filter(|f| FORMATS.contains(f))
            .ok_or_else(|| bad("paste_format", "format must be plain or rtf"))?,
    };
    let rtf = text.starts_with(RTF_HEADER);
    let typed = rtf || text.starts_with(EPS_HEADER);
    if (format == "rtf") != rtf || (format == "plain" && typed) {
        return Err(bad(
            "paste_format_mismatch",
            "rtf text must start with {\\rtf; plain text must not start with an RTF or EPS header",
        ));
    }
    if let Some(word) = rtf.then(|| active_rtf_word(text)).flatten() {
        return Err(bad(
            "paste_rtf_active",
            format!("the RTF control word \\{word} embeds or links content"),
        ));
    }
    Ok(())
}

/// The driver's `press_key` arguments of the paste chord, for the granted window.
pub fn driver_args(scope: LeaseScope) -> Value {
    json!({"pid": scope.pid, "window_id": scope.window_id, "key": "v", "modifiers": ["cmd"]})
}

fn failed(code: &str, detail: &str) -> Value {
    json!({"ok": false, "code": code, "error": detail})
}

/// The app's front normal window (layer 0), and whether the app is frontmost.
fn front_of(windows: &[WindowRecord], pid: u32) -> (Option<u64>, bool) {
    let app_front = windows
        .iter()
        .find(|w| w.pid == pid && w.layer == 0)
        .map(|w| w.window_id);
    let frontmost = windows.iter().find(|w| w.layer == 0).map(|w| w.pid) == Some(pid);
    (app_front, frontmost)
}

fn not_front(window: u64, front: Option<u64>) -> Value {
    let detail =
        format!("window {window} is not the app's front window ({front:?}); focus it first");
    failed(NOT_FRONT, &detail)
}

impl<L: Launcher> Inner<L> {
    /// Run a checked [`PASTE_TOOL`] call; the reply, its outcome and its audit fields.
    ///
    /// Postcondition: once the prior clipboard was read, the clipboard holds
    /// it again, or the reply is `clipboard_restore_failed` and the clipboard
    /// was cleared (`clipboard_cleared` says whether that worked). #14056: `ok`
    /// is true only when the pasted text was seen in the window afterwards.
    /// Test: `plain_paste_sends_cmd_v_and_restores_the_prior_clipboard`,
    /// `unconfirmed_paste_is_not_ok`, `background_plain_paste_uses_the_ax_text_route`,
    /// `rtf_paste_restores_a_rich_prior_clipboard`,
    /// `paste_restores_the_clipboard_when_the_key_fails`,
    /// `paste_restores_the_clipboard_when_the_write_fails`,
    /// `failed_restore_clears_the_clipboard`, `failed_restore_and_clear_report_it`,
    /// `prior_clipboard_with_other_types_is_refused_before_any_write`.
    pub(crate) fn paste(
        &mut self,
        args: &Map<String, Value>,
        scope: LeaseScope,
    ) -> (Value, Outcome, Map<String, Value>) {
        let pb = std::sync::Arc::clone(&self.pasteboard);
        let text = args.get("text").and_then(Value::as_str).unwrap_or_default();
        let format = args
            .get("format")
            .and_then(Value::as_str)
            .unwrap_or("plain");
        let mut audit = Map::new();
        audit.insert("paste_format".into(), json!(format));
        audit.insert("clipboard_bytes".into(), json!(text.len()));
        // #14056: route, refusals and the pre-paste read-back come before any clipboard use.
        let frontmost = match self.paste_route(scope, format) {
            Ok(f) => f,
            Err(reply) => return (reply, Outcome::Known, audit),
        };
        let route = if frontmost { "cmd_v" } else { "ax_text" };
        audit.insert("paste_route".into(), json!(route));
        let Some(shown) = paste_confirm::expected(text, format) else {
            let detail = "the text shows nothing a read-back could find";
            return (
                failed(paste_confirm::UNVERIFIABLE, detail),
                Outcome::Known,
                audit,
            );
        };
        let before = match self.paste_values(scope) {
            Ok(b) => b,
            Err(e) => {
                let detail = format!("the window could not be read before the paste: {e}");
                return (
                    failed(paste_confirm::UNVERIFIABLE, &detail),
                    Outcome::Known,
                    audit,
                );
            }
        };
        if !frontmost {
            // #14056: a background app takes the AX insert; the clipboard is never used.
            let (reply, outcome) = self.paste_ax(scope, text, &shown, &before);
            if let Some(c) = reply.get("confirmation") {
                audit.insert("confirmed".into(), c["confirmed"].clone());
            }
            return (reply, outcome, audit);
        }
        // #13165: only a clipboard of plain text and RTF comes back whole.
        let types = match pb.types() {
            Ok(t) => t,
            Err(e) => return (failed("clipboard_error", &e), Outcome::Known, audit),
        };
        audit.insert("prior_types".into(), json!(types.len()));
        if let Some(other) = types.iter().find(|t| !TEXT_TYPES.contains(&t.as_str())) {
            let detail = format!("the clipboard holds {other}, which could not be restored");
            return (
                failed("paste_prior_not_text", &detail),
                Outcome::Known,
                audit,
            );
        }
        let prior = match pb.read_rich(MAX_BYTES + 1) {
            Ok(p) => p,
            Err(e) => return (failed("clipboard_error", &e), Outcome::Known, audit),
        };
        audit.insert("prior_bytes".into(), json!(prior.len()));
        if prior.len() > MAX_BYTES {
            let detail = format!("the clipboard is over the {MAX_BYTES}-byte restore cap");
            return (
                failed("paste_prior_too_large", &detail),
                Outcome::Known,
                audit,
            );
        }
        // #13165: an empty clipboard has nothing to restore; fail closed.
        let prior = match String::from_utf8(prior) {
            Ok(p) if !p.is_empty() => p,
            _ => {
                let detail = "the clipboard holds no UTF-8 text, so it could not be restored";
                return (
                    failed("paste_prior_not_text", detail),
                    Outcome::Known,
                    audit,
                );
            }
        };
        let (mut reply, outcome) = match pb.write(text) {
            Err(e) => (failed("clipboard_error", &e), Outcome::Known),
            Ok(()) => self.paste_key(scope, &shown, &before),
        };
        if let Some(c) = reply.get("confirmation") {
            audit.insert("confirmed".into(), c["confirmed"].clone());
        }
        // #13165: the prior clipboard returns on every path once it was read.
        let restored = pb.write(&prior);
        audit.insert("clipboard_restored".into(), json!(restored.is_ok()));
        if let Err(e) = restored {
            let cleared = pb.write("").is_ok();
            audit.insert("clipboard_cleared".into(), json!(cleared));
            let detail = format!("the prior clipboard could not be restored: {e}");
            reply = json!({"ok": false, "code": "clipboard_restore_failed", "error": detail,
                "cleared": cleared, "paste": reply});
        }
        (reply, outcome, audit)
    }

    /// The route of a paste: `true` sends `cmd+v`, `false` the AX insert (#14056).
    ///
    /// Why: cua-driver posts the key to a background pid, where TextEdit drops it.
    /// What: one window-list read; refuses [`NOT_FRONT`] unless the granted
    /// window is the app's front normal window, a failed read, and an RTF
    /// paste into an app whose window is not the frontmost one
    /// ([`RTF_NOT_FRONTMOST`]): the AX insert carries plain text only, and
    /// fronting the app would take the user's focus.
    /// Test: `background_rtf_paste_is_refused_before_the_clipboard`,
    /// `paste_into_a_window_that_is_not_front_is_refused_and_restored`.
    fn paste_route(&self, scope: LeaseScope, format: &str) -> Result<bool, Value> {
        let frontmost = self.paste_front_window(scope)?;
        if !frontmost && format == "rtf" {
            let detail = "the app is not frontmost and an RTF paste needs cmd+v in the front app; \
                          bring the window to front first, or paste plain text";
            return Err(failed(RTF_NOT_FRONTMOST, detail));
        }
        Ok(frontmost)
    }

    /// Whether the app is frontmost, from one window-list read (#14056).
    ///
    /// Refuses [`NOT_FRONT`] unless the granted window is the app's front
    /// normal window, and a failed read.
    pub(crate) fn paste_front_window(&self, scope: LeaseScope) -> Result<bool, Value> {
        let windows = self
            .windows
            .on_screen()
            .map_err(|e| failed(crate::window_order::UNAVAILABLE, &e))?;
        let (front, frontmost) = front_of(&windows, scope.pid);
        if front != Some(scope.window_id) {
            return Err(not_front(scope.window_id, front));
        }
        Ok(frontmost)
    }

    /// Send `cmd+v` to the granted window, confirm by text read-back, let the app read.
    ///
    /// Why: the key goes to the app's key window, which may not be the granted one.
    /// What: refuses [`NOT_FRONT`] unless the app's frontmost normal window
    /// (layer 0) in the window server's list is the granted window, read just
    /// before the key; a failed list read refuses too. #14056: an app no
    /// longer frontmost refuses [`APP_NOT_FRONTMOST`], and a key whose text
    /// is not seen in the window afterwards answers `paste_unconfirmed`.
    /// Test: `paste_into_a_window_that_is_not_front_is_refused_and_restored`,
    /// `unconfirmed_paste_is_not_ok`, `paste_refuses_an_app_that_lost_the_front`.
    fn paste_key(
        &mut self,
        scope: LeaseScope,
        shown: &str,
        before: &paste_confirm::Values,
    ) -> (Value, Outcome) {
        match self.paste_front_window(scope) {
            Err(reply) => return (reply, Outcome::Known),
            Ok(false) => {
                // #14056: the user switched apps; a key now would reach a background app.
                let detail = "the app is no longer frontmost; cmd+v would not reach it";
                return (failed(APP_NOT_FRONTMOST, detail), Outcome::Known);
            }
            Ok(true) => {}
        }
        let (mut reply, outcome) = self.drive("press_key", &driver_args(scope), scope);
        if reply["ok"] != json!(true) {
            return (reply, outcome);
        }
        let confirmation = self.paste_observed(scope, shown, before, &reply["result"]);
        std::thread::sleep(RESTORE_SETTLE);
        if confirmation["confirmed"] != json!(true) {
            // #14056: "Pressed v" and a changed window are no proof the text arrived.
            return (
                paste_confirm::unconfirmed(&reply, confirmation, scope.window_id),
                outcome,
            );
        }
        reply["confirmation"] = confirmation;
        (reply, outcome)
    }
}
