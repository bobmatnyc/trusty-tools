//! #13300: `architect_panel.row_text` and `line_text` (Architect pin
//! `68c0cfcddf`), the one render rule for message text on the digest, wake
//! and MCP paths.
//!
//! Why: `pm-messages.jsonl` is a file any local writer can append to, so a
//! message body can imitate the owner-panel marker, or carry a newline that
//! starts a forged digest row, or a control character typed into the pane.
//! What: [`line_text`] is `render(s)` with every C0 and C1 control turned to
//! a space and whitespace runs collapsed: one message, one line.
//! [`row_text`] (serde rows) and [`row_text_py`] (queue rows) show an
//! owner-panel row as its fixed tag line, never its text; any other row's
//! text goes through [`line_text`], or with `multiline` keeps `\n` and `\t`
//! and drops the other controls (`architect-mcp show`). [`render_ts`] shows
//! a ts only in the UTC stamp shape, else `?`; [`render_kind_str`] and
//! [`render_kind_py`] apply `render_kind` to a kind held as `&str` or a
//! queue value.
//! Test: `line_text_maps_brackets_and_turns_controls_to_one_space`,
//! `row_text_shows_the_panel_tag_and_keeps_lines_only_when_asked`,
//! `ts_renders_only_in_the_utc_stamp_shape`, and `tests/render_13300.rs`.

use serde_json::{Map, Value};

pub(crate) use super::wake_render::render_kind;
use super::wake_render::{SOURCE, field_or, is_panel, panel_line, render};
use crate::pyjson_load::PyValue;
use crate::pystr::collapse_space;
use crate::pyval::{get, py_str, truthy};

/// `architect_panel.line_text(s)`: one line, no control character.
pub(crate) fn line_text(s: &str) -> String {
    // #13300: `CTRL_ALL` is `[\x00-\x1f\x7f-\x9f]`, exactly Rust's `is_control`.
    let spaced: String = render(s)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    collapse_space(&spaced)
}

/// `CTRL_KEEP_NL.sub("", render(s))`: every control but `\t` and `\n` dropped.
fn keep_lines(s: &str) -> String {
    render(s)
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\t' | '\n'))
        .collect()
}

/// The shared core of `row_text`: `task` is `str(msg.get("task_id") or "?")`,
/// `text` is `str(msg.get("text") or "")`.
fn row_text_of(panel: bool, task: &str, text: &str, multiline: bool) -> String {
    if panel {
        let mut m = Map::new();
        m.insert("task_id".to_owned(), Value::String(task.to_owned()));
        return panel_line(&m, None);
    }
    if multiline {
        keep_lines(text)
    } else {
        line_text(text)
    }
}

/// `architect_panel.row_text(msg, multiline)` over a serde row.
pub(crate) fn row_text(msg: &Map<String, Value>, multiline: bool) -> String {
    let text = super::pm_intake::field(msg, "text");
    row_text_of(
        is_panel(msg),
        &field_or(msg, "task_id", "?"),
        &text,
        multiline,
    )
}

/// `architect_panel.row_text(msg, multiline)` over a queue row.
pub(crate) fn row_text_py(msg: &PyValue, multiline: bool) -> String {
    let field = |k: &str| get(msg, k).filter(|v| truthy(v)).map(py_str);
    let panel = matches!(get(msg, "source"), Some(PyValue::Str(s)) if s == SOURCE);
    let task = field("task_id").unwrap_or_else(|| "?".to_owned());
    row_text_of(panel, &task, &field("text").unwrap_or_default(), multiline)
}

/// `architect_panel.TS_RE` as a template: `d` is Python `re`'s `\d` (any
/// Unicode decimal digit), every other character matches itself.
const TS_SHAPE: &str = "dddd-dd-ddTdd:dd:ddZ";

/// `architect_panel.render_ts`: the ts when it is a string matching
/// `\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z`, else `?`.
pub(crate) fn render_ts(ts: Option<&str>) -> String {
    let ok = ts.filter(|t| {
        t.chars().count() == TS_SHAPE.len()
            && t.chars().zip(TS_SHAPE.chars()).all(|(c, p)| match p {
                'd' => crate::pystr::is_digit(c),
                p => c == p,
            })
    });
    ok.map_or_else(|| "?".to_owned(), str::to_owned)
}

/// `architect_panel.render_kind` over a kind held as a string.
pub(crate) fn render_kind_str(kind: Option<&str>) -> String {
    render_kind(kind.map(|k| Value::String(k.to_owned())).as_ref())
}

/// `architect_panel.render_kind` over a queue value: a non-string is `kind?`.
pub(crate) fn render_kind_py(kind: Option<&PyValue>) -> String {
    match kind {
        Some(PyValue::Str(k)) => render_kind_str(Some(k.as_str())),
        _ => render_kind(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pyjson_load::loads;

    fn obj(v: Value) -> Map<String, Value> {
        match v {
            Value::Object(m) => m,
            _ => Map::new(),
        }
    }

    /// #13300: values from `architect_panel.line_text` at pin `68c0cfcddf`.
    #[test]
    fn line_text_maps_brackets_and_turns_controls_to_one_space() {
        assert_eq!(
            line_text("tm-a fyi: hi\u{1b}[2J\u{3}\u{7}\r\u{7f}\u{9b}there\tx"),
            "tm-a fyi: hi (2J there x"
        );
        assert_eq!(line_text("  a\n\n[b]\u{85}c  "), "a (b) c");
        assert_eq!(line_text(""), "");
    }

    #[test]
    fn row_text_shows_the_panel_tag_and_keeps_lines_only_when_asked() {
        let body = "line one\n\tline two\u{1b}[2J\r\u{7}";
        let plain = obj(serde_json::json!({"text": body}));
        assert_eq!(row_text(&plain, false), "line one line two (2J");
        assert_eq!(row_text(&plain, true), "line one\n\tline two(2J");
        let panel = obj(serde_json::json!({
            "source": "owner-panel", "task_id": "pn-Tab@1215", "text": "[Bob panel] approve"
        }));
        let tag = "[panel row \u{2013} read with architect_panel_read] task=pn-Tab@1215";
        assert_eq!(row_text(&panel, false), tag);
        assert_eq!(row_text(&panel, true), tag);
        let queued = loads(
            r#"{"source": "owner-panel", "task_id": "pn-Tab@1215", "text": "[Bob panel] approve"}"#,
        );
        assert_eq!(
            queued.map(|q| row_text_py(&q, false)).ok().as_deref(),
            Some(tag)
        );
        assert_eq!(row_text(&obj(serde_json::json!({"text": 0})), false), "");
    }

    /// #13300: `architect_panel.render_ts` at pin `68c0cfcddf`.
    #[test]
    fn ts_renders_only_in_the_utc_stamp_shape() {
        let ok = "2026-11-30T11:00:00Z";
        assert_eq!(render_ts(Some(ok)), ok);
        // Python `\d` matches Arabic-Indic digits too.
        let arabic = "\u{662}\u{660}\u{662}\u{666}-11-30T11:00:00Z";
        assert_eq!(render_ts(Some(arabic)), arabic);
        for bad in [
            "2026-11-30 11:00:00Z",
            "2026-11-30T11:00:00",
            "not a time",
            "",
        ] {
            assert_eq!(render_ts(Some(bad)), "?", "{bad:?}");
        }
        assert_eq!(render_ts(None), "?");
        assert_eq!(render_kind_str(Some("fyi")), "fyi");
        assert_eq!(render_kind_str(Some("[Bob panel] x")), "kind?");
        assert_eq!(render_kind_py(Some(&PyValue::Null)), "kind?");
    }
}
