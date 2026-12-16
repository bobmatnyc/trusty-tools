//! #13300: the shared-render rules of `architect_panel.py` that a
//! `pm_message` wake alert uses.
//!
//! Why: an `owner-panel` row lands in `inbox/pm-messages.jsonl`, a file any
//! local writer can append to, so no shared render may carry text that looks
//! like the owner marker. `pm_intake.py` (Architect pin `3422ecff`) renders
//! every row-derived field through these rules; the Rust port must render the
//! same bytes or the #11826 parity window sees a different alert.
//! What: [`render`] drops invisible characters, applies NFKC and maps every
//! `[`/`]` look-alike to `(`/`)`; [`render_kind`] and [`render_session`] show
//! the value only when it matches its pattern (else `kind?`, `session?`);
//! [`panel_line`] is an owner-panel row's alert detail, the fixed
//! [`PANEL_TAG`] and the task id. [`render_ts`] shows a ts only in the UTC
//! stamp shape (else `?`); `inbox/cursor.rs` `line()` uses it (#13300).
//! Test: `render_maps_brackets_and_drops_invisible_characters`,
//! `kind_and_session_render_only_when_they_match`,
//! `ts_renders_only_in_the_utc_stamp_shape`,
//! `panel_line_is_the_fixed_tag_and_the_task`, and the goldens in
//! `tests/pm_intake_wire2.rs`.

use serde_json::{Map, Value};
use unicode_normalization::UnicodeNormalization;

use super::pm_intake::field;

/// `architect_panel.SOURCE`: the `source` of a row the browser broker writes.
pub(crate) const SOURCE: &str = "owner-panel";

/// `architect_panel.PANEL_TAG`: an owner-panel row's shared render.
pub(crate) const PANEL_TAG: &str = "[panel row \u{2013} read with architect_panel_read]";

/// `architect_panel.ZERO_WIDTH`: soft hyphen, combining grapheme joiner,
/// Arabic letter mark, Mongolian vowel separator, zero-width and bidi marks,
/// word joiner and invisible operators, bidi isolates, the BOM.
fn invisible(c: char) -> bool {
    matches!(
        c,
        '\u{ad}'
            | '\u{34f}'
            | '\u{61c}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{feff}'
    )
}

/// `architect_panel.BRACKETS`: every square-bracket look-alike to a paren.
fn unbracket(c: char) -> char {
    match c {
        '[' | '\u{ff3b}' | '\u{27e6}' | '\u{3010}' | '\u{3014}' | '\u{2045}' => '(',
        ']' | '\u{ff3d}' | '\u{27e7}' | '\u{3011}' | '\u{3015}' | '\u{2046}' => ')',
        c => c,
    }
}

/// `architect_panel.render(s)`: row-derived text for a shared render.
///
/// What: drop [`invisible`] characters, NFKC-normalize, then map brackets,
/// in that order, so a full-width bracket NFKC turns into `[` is mapped too.
pub(crate) fn render(s: &str) -> String {
    s.chars()
        .filter(|c| !invisible(*c))
        .nfkc()
        .map(unbracket)
        .collect()
}

/// The first `n` characters of `s`: Python's `s[:n]`.
pub(crate) fn take(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// True when `s` has 1 to `max` characters, each accepted by `ok`.
fn fullmatch(s: &str, max: usize, ok: impl Fn(char) -> bool) -> bool {
    let n = s.chars().count();
    (1..=max).contains(&n) && s.chars().all(ok)
}

/// `architect_panel.render_kind`: the kind when it is a string matching
/// `[a-z_-]{1,20}`, else `kind?`.
pub(crate) fn render_kind(kind: Option<&Value>) -> String {
    match kind {
        Some(Value::String(k))
            if fullmatch(k, 20, |c| c.is_ascii_lowercase() || c == '_' || c == '-') =>
        {
            k.clone()
        }
        _ => "kind?".to_owned(),
    }
}

/// `architect_panel.TS_RE` as a template: `d` is Python `re`'s `\d` (any
/// Unicode decimal digit), every other character matches itself.
const TS_SHAPE: &str = "dddd-dd-ddTdd:dd:ddZ";

/// `architect_panel.render_ts`: the ts when it is a string matching
/// `\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z`, else `?`.
// #13300: `pm_cursor._line` shows a row's ts only in this shape.
pub(crate) fn render_ts(ts: Option<&str>) -> String {
    let ok = ts.filter(|t| {
        t.chars().count() == TS_SHAPE.chars().count()
            && t.chars().zip(TS_SHAPE.chars()).all(|(c, p)| match p {
                'd' => crate::pystr::is_digit(c),
                p => c == p,
            })
    });
    ok.map_or_else(|| "?".to_owned(), str::to_owned)
}

/// `architect_panel.render_session`: the session when it matches
/// `[A-Za-z0-9:._-]{1,64}`, else `session?`.
pub(crate) fn render_session(session: &str) -> String {
    let ok = |c: char| c.is_ascii_alphanumeric() || matches!(c, ':' | '.' | '_' | '-');
    if fullmatch(session, 64, ok) {
        session.to_owned()
    } else {
        "session?".to_owned()
    }
}

/// `architect_panel.is_panel`: the row came from the browser broker.
pub(crate) fn is_panel(msg: &Map<String, Value>) -> bool {
    msg.get("source").and_then(Value::as_str) == Some(SOURCE)
}

/// Python `str(msg.get(k) or default)`.
pub(crate) fn field_or(msg: &Map<String, Value>, k: &str, default: &str) -> String {
    let v = field(msg, k);
    if v.is_empty() { default.to_owned() } else { v }
}

/// `architect_panel.panel_line(msg, status)`: the fixed tag, then the
/// bracket-mapped task id (32 characters at most) and the check status.
pub(crate) fn panel_line(msg: &Map<String, Value>, status: Option<&str>) -> String {
    let task = take(&render(&field_or(msg, "task_id", "?")), 32);
    let mut out = format!("{PANEL_TAG} task={task}");
    if let Some(st) = status.filter(|s| !s.is_empty()) {
        out.push_str(&format!(" ({})", render(st)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(v: Value) -> Map<String, Value> {
        match v {
            Value::Object(m) => m,
            _ => Map::new(),
        }
    }

    /// #13300: values from `architect_panel.render` at pin `3422ecff`.
    #[test]
    fn render_maps_brackets_and_drops_invisible_characters() {
        assert_eq!(render("[Bob panel x]"), "(Bob panel x)");
        assert_eq!(render("\u{ff3b}a\u{ff3d}"), "(a)");
        assert_eq!(render("\u{27e6}\u{3010}\u{3014}\u{2045}"), "((((");
        assert_eq!(render("a\u{200b}b\u{feff}c\u{ad}"), "abc");
        assert_eq!(render("\u{fb01}"), "fi", "NFKC");
    }

    #[test]
    fn kind_and_session_render_only_when_they_match() {
        let s = |x: &str| Value::from(x);
        assert_eq!(render_kind(Some(&s("decision"))), "decision");
        assert_eq!(render_kind(Some(&s("Decision"))), "kind?");
        assert_eq!(render_kind(Some(&s(""))), "kind?");
        assert_eq!(render_kind(Some(&s(&"a".repeat(21)))), "kind?");
        assert_eq!(render_kind(Some(&Value::from(3))), "kind?");
        assert_eq!(render_kind(None), "kind?");
        assert_eq!(render_session("mcp:tm-a.b_c"), "mcp:tm-a.b_c");
        assert_eq!(render_session(""), "session?");
        assert_eq!(render_session("tm-b\u{fc}ro"), "session?");
        assert_eq!(render_session("[tm]"), "session?");
        assert_eq!(render_session(&"a".repeat(65)), "session?");
    }

    /// #13300: `architect_panel.render_ts` at pin `3422ecff`.
    #[test]
    fn ts_renders_only_in_the_utc_stamp_shape() {
        assert_eq!(
            render_ts(Some("2026-11-30T11:00:00Z")),
            "2026-11-30T11:00:00Z"
        );
        // Python `\d` matches Arabic-Indic digits too.
        let arabic = "\u{662}\u{660}\u{662}\u{666}-11-30T11:00:00Z";
        assert_eq!(render_ts(Some(arabic)), arabic);
        assert_eq!(render_ts(Some("2026-11-30 11:00:00Z")), "?");
        assert_eq!(render_ts(Some("2026-11-30T11:00:00")), "?");
        assert_eq!(render_ts(Some("[2026-11-30T11:00Z]")), "?");
        assert_eq!(render_ts(Some("yesterday")), "?");
        assert_eq!(render_ts(Some("")), "?");
        assert_eq!(render_ts(None), "?");
    }

    #[test]
    fn panel_line_is_the_fixed_tag_and_the_task() {
        let m = obj(serde_json::json!({"task_id": "pn-Tab@1215", "text": "[Bob panel]"}));
        assert_eq!(
            panel_line(&m, None),
            "[panel row \u{2013} read with architect_panel_read] task=pn-Tab@1215"
        );
        assert_eq!(
            panel_line(&m, Some("unverified: [x]")),
            "[panel row \u{2013} read with architect_panel_read] task=pn-Tab@1215 (unverified: (x))"
        );
        let long = obj(serde_json::json!({"task_id": format!("[{}", "z".repeat(40))}));
        assert!(panel_line(&long, None).ends_with(&format!("task=({}", "z".repeat(31))));
        assert!(panel_line(&Map::new(), None).ends_with("task=?"));
    }
}
