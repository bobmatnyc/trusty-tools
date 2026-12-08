//! `owner_item_check.uncut` and the PM-doc alerts of `il_dashboard_sync.py` (#12294, freeze 2b2096bf06).
//!
//! Why: a PM decision or blocker reaches the owner whole: a title the PM
//! ledger cut at an ellipsis loses its cut tail (never a half word), and a
//! field holding a command outside a copy block becomes a pointer.
//! What: [`uncut`] ports `owner_item_check.uncut`; [`guard_fields`] runs
//! `owner_item_check.refusal` (PR A's [`crate::il::owner_item::refusal`])
//! over a new PM doc's title, summary and detail and replaces each refused
//! field, adding one alert line per case.
//! Test: `uncut_matches_owner_item_check`, `guard_fields_replaces_a_command_with_a_pointer`,
//! `ilsync_goldens_replay_against_the_port` (`pm-sweep-cut-title`, `pm-sweep-inline-command`).

use crate::il::Json;
use crate::il::owner_item::{cut_end, refusal};
use crate::pystr::{is_space, strip};

/// Why: a cut title is written without its cut tail, never with half a word.
/// What: `uncut(text)`: `(stripped text, false)` when it does not end in an
/// ellipsis; else the ellipsis and the partial last word removed, trailing
/// ` ,;:(-` trimmed, and `true`.
/// Test: `uncut_matches_owner_item_check`.
pub fn uncut(text: &str) -> (String, bool) {
    let t = strip(text);
    if !cut_end(t) {
        return (t.to_owned(), false);
    }
    // CUT_END.sub("", t): `t` is stripped, so the ellipsis is its last characters.
    let t = t
        .strip_suffix('…')
        .or_else(|| t.strip_suffix("..."))
        .unwrap_or(t)
        .trim_end_matches(is_space);
    let t = if t.contains(' ') {
        // `t.rsplit(None, 1)[0]`: everything before the last whitespace run.
        match t.rfind(is_space) {
            Some(i) => t[..i].trim_end_matches(is_space),
            None => t,
        }
    } else {
        t
    };
    (
        t.trim_end_matches([' ', ',', ';', ':', '(', '-'])
            .to_owned(),
        true,
    )
}

/// Why: the owner runs no command written inline, and the ask is never dropped.
/// What: the `new_pm_decision` loop at 2b2096bf06: per field of `title`,
/// `summary`, `detail` present in `doc`, a refusal replaces it with a pointer
/// to PM item `id` (the title keeps `<session>: `) and adds an alert.
/// Test: `guard_fields_replaces_a_command_with_a_pointer`.
pub fn guard_fields(doc: &mut Json, id: &str, session: &str, alerts: &mut Vec<String>) {
    let pointer = format!(
        "PM item {id} ({session}): its text holds a command outside a copy block, so it is not copied here. Read it in that PM ledger."
    );
    for field in ["title", "summary", "detail"] {
        let Some(text) = doc.get(field).and_then(Json::as_str).map(str::to_owned) else {
            continue;
        };
        if let Some(why) = refusal(&[(field, text.as_str())]) {
            alerts.push(format!(
                "{id}: {why}; the {field} is replaced by a pointer, ask {session} to refile with the command in a fenced block"
            ));
            let new = if field == "title" {
                format!("{session}: {pointer}")
            } else {
                pointer.clone()
            };
            doc.set(field, new);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::il::json::obj;

    #[test]
    fn uncut_matches_owner_item_check() {
        // Expected values: owner_item_check.uncut at 2b2096bf06.
        let cases = [
            ("  Pick a parser  ", ("Pick a parser", false)),
            (
                "Pick the parser for the wid…",
                ("Pick the parser for the", true),
            ),
            (
                "Pick the parser, then the lex...",
                ("Pick the parser, then the", true),
            ),
            ("Rotate the key (soon -…", ("Rotate the key (soon", true)),
            ("single…", ("single", true)),
            ("a\nb…", ("a\nb", true)),
            ("x  y\tz …", ("x  y", true)),
            ("", ("", false)),
        ];
        for (input, (want, cut)) in cases {
            assert_eq!(uncut(input), (want.to_owned(), cut), "{input:?}");
        }
    }

    #[test]
    fn guard_fields_replaces_a_command_with_a_pointer() {
        let mut doc = obj([
            ("title", "pm-a: Rotate the key".into()),
            ("summary", "then run cargo --version and report".into()),
        ]);
        let mut alerts = Vec::new();
        guard_fields(&mut doc, "al-D01", "pm-a", &mut alerts);
        assert_eq!(
            doc.get("title").and_then(Json::as_str),
            Some("pm-a: Rotate the key")
        );
        let summary = doc
            .get("summary")
            .and_then(Json::as_str)
            .unwrap_or_default();
        assert!(
            summary.starts_with("PM item al-D01 (pm-a): its text holds a command"),
            "{summary}"
        );
        assert_eq!(alerts.len(), 1, "{alerts:?}");
        assert!(alerts[0].starts_with("al-D01: summary holds a command outside a copy block"));
    }
}
