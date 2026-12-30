//! The hook's line about the memory search, and its previews (#14232).

use serde_json::json;

use super::super::filter::{RecalledDrawer, filter_drawers_by_relevance_floor};
use super::super::format::{
    compose_within, drawer_bullet, drawer_preview, preview_with_matches, recut_previews,
};
use super::super::{DRAWER_PREVIEW_CHARS, INJECTION_BYTE_CAP};
use super::*;

fn drawer(content: &str, score: f32, exact: &[&str]) -> RecalledDrawer {
    RecalledDrawer {
        content: content.into(),
        tags: Vec::new(),
        layer: Some(2),
        score: Some(score),
        exact: exact.iter().map(|l| l.to_string()).collect(),
    }
}

fn noted(note: &str) -> MemorySearch {
    MemorySearch {
        note: Some(note.into()),
        ..MemorySearch::default()
    }
}

#[test]
fn the_literals_come_from_the_full_prompt() {
    let literals = ["#5290".to_string()];
    let args = recall_args("p", "a shortened prompt", &literals, 12).expect("a call");
    assert_eq!(args["query"], "a shortened prompt");
    assert_eq!(args["literals"], json!(["#5290"]));

    let args = recall_args("p", "", &literals, 12).expect("a call");
    assert_eq!(args["query"], "#5290", "nothing else is left to ask");

    let args = recall_args("p", "no number here", &[], 12).expect("a call");
    assert!(args.get("literals").is_none());
    assert!(recall_args("p", " ", &[], 12).is_none());

    let many: Vec<String> = (100..900).map(|n| format!("#{n}")).collect();
    let args = recall_args("p", "a log", &many, 12).expect("a call");
    assert_eq!(args["literals"].as_array().map(Vec::len), Some(MOST_SENT));
}

#[test]
fn the_note_is_kept_for_a_literal_or_a_bad_state() {
    let of = |search: Value| MemorySearch::note_of(&json!({ "text_search": search }));
    let counted = json!([{ "literal": "#5290", "found": 0 }]);
    assert_eq!(
        of(json!({ "state": "ok", "exact": counted, "note": "No memory." })).as_deref(),
        Some("No memory.")
    );
    assert_eq!(
        of(json!({ "state": "ok", "exact": [], "note": "No memory." })),
        None
    );
    assert_eq!(
        of(json!({ "state": "partial", "exact": [], "note": "Unsure." })).as_deref(),
        Some("Unsure.")
    );
    assert!(of(json!({ "state": "failed" })).is_some(), "never silent");
    assert_eq!(MemorySearch::note_of(&json!({ "results": [] })), None);
}

#[test]
fn the_line_counts_what_the_filters_held_back() {
    let none = HeldBack::default();
    let failed = MemorySearch::unanswered();
    assert_eq!(search_line(&failed, none).as_deref(), Some(NO_ANSWER));
    assert_eq!(search_line(&MemorySearch::default(), none), None);
    let search = noted("2 shown of 2 that hold #5290.");
    let held = HeldBack {
        by_filter: 1,
        by_size: 0,
    };
    assert_eq!(
        search_line(&search, held).as_deref(),
        Some(
            "2 shown of 2 that hold #5290. 1 of them held back here by the tag or project filter."
        )
    );
}

/// With exact lookup off a failed search is the empty search it always was:
/// no line, the whole size limit, and the other sections byte for byte.
#[test]
fn with_the_switch_off_a_failure_changes_nothing() {
    let none = HeldBack::default();
    let on = MemorySearch::failed(true, "refused");
    assert_eq!(search_line(&on, none).as_deref(), Some(NO_ANSWER));
    let off = search_line(&MemorySearch::failed(false, "refused"), none);
    assert_eq!(off, None);
    let facts = "- a fact\n".repeat(2000);
    let before = compose_within(INJECTION_BYTE_CAP, Some(&facts), &[], 0, &[], None);
    let room = room_below(off.as_deref());
    let block = compose_within(room, Some(&facts), &[], 0, &[], None);
    assert_eq!(with_line(off.as_deref(), &block), before);
}

/// The size limit cuts memories, never the line, and the sum stays within it.
#[test]
fn the_line_stands_above_everything_else() {
    let search = noted("1 shown of 1 that holds #5290.");
    let facts = "- a fact\n".repeat(2000);
    let line = search_line(&search, HeldBack::default());
    let block = compose_within(room_below(line.as_deref()), Some(&facts), &[], 0, &[], None);
    let held = HeldBack {
        by_filter: 0,
        by_size: 1,
    };
    let body = with_line(search_line(&search, held).as_deref(), &block);
    assert!(body.starts_with("1 shown of 1 that holds #5290. 1 of them cut here"));
    assert!(body.len() <= INJECTION_BYTE_CAP, "{}", body.len());
    assert_eq!(with_line(None, "x"), "x");
    assert_eq!(room_below(None), INJECTION_BYTE_CAP);
}

/// A very long line leaves room for the memories, and the limit holds.
#[test]
fn a_very_long_note_never_empties_the_block() {
    let one_token = format!("1 shown of 1 that holds {}.", "aB".repeat(4000));
    let line_of = |n: usize| {
        format!(
            "The search found no memory in this store that holds {}. ",
            "aB".repeat(n / 2)
        )
    };
    // Two bytes for each character, so the cut meets no boundary by luck.
    let accents = "\u{e9}".repeat(6000);
    for note in [
        one_token,
        line_of(1024).repeat(8),
        line_of(128).repeat(8),
        accents,
    ] {
        let search = noted(&note);
        let rows = [drawer("closes #5290 today", 0.5, &["#5290"])];
        let line = search_line(&search, HeldBack::default());
        let block = compose_within(room_below(line.as_deref()), None, &rows, 0, &[], None);
        assert!(block.contains("closes #5290 today"), "{block}");
        let held = HeldBack {
            by_filter: 0,
            by_size: 1,
        };
        let body = with_line(search_line(&search, held).as_deref(), &block);
        assert!(body.len() <= INJECTION_BYTE_CAP, "{}", body.len());
        assert!(body.contains("1 of them cut here"), "{body}");
    }
}

#[test]
fn the_floor_keeps_an_exact_match() {
    let rows = vec![
        drawer("holds #5290", 0.05, &["#5290"]),
        drawer("near", 0.05, &[]),
    ];
    let out = filter_drawers_by_relevance_floor(rows, 0.35);
    assert_eq!((out.kept.len(), out.withheld), (1, 1));
    assert_eq!(out.kept[0].content, "holds #5290");
}

#[test]
fn a_preview_is_cut_around_the_match() {
    let long = format!(
        "{}closes #5290 today {}",
        "word ".repeat(100),
        "end ".repeat(100)
    );
    let preview = preview_with_matches(&long, &["#5290".to_string()]);
    assert!(preview.contains("closes #5290 today"), "{preview}");
    assert!(preview.starts_with('\u{2026}') && preview.ends_with('\u{2026}'));
    assert!(preview.chars().count() <= DRAWER_PREVIEW_CHARS);

    let last = format!("{}closes #5290", "word ".repeat(100));
    let preview = preview_with_matches(&last, &["#5290".to_string()]);
    assert!(preview.ends_with("closes #5290"), "{preview}");
    // Without a match the preview is the one the backfill report expects.
    let usual = super::super::format::drawer_preview(&long);
    assert_eq!(preview_with_matches(&long, &[]), usual);
}

/// Only a drawer that is shown with another text than its usual preview is
/// logged, and one that the size limit cut out is not.
#[test]
fn a_recut_preview_is_logged_when_it_is_shown() {
    let long = format!("{}closes #5290 today", "word ".repeat(100));
    let recut = drawer(&long, 0.5, &["#5290"]);
    let usual = drawer("short, holds #5290", 0.5, &["#5290"]);
    let rows = [recut, usual];
    let whole = compose_within(INJECTION_BYTE_CAP, None, &rows, 0, &[], None);
    let want = [drawer_preview(&long)];
    assert_eq!(recut_previews(&rows, &whole), want);

    // The heading and the start of the first bullet, then the limit.
    let head = whole.find("- ").expect("a bullet");
    assert!(whole[head..].starts_with(&drawer_bullet(&rows[0])));
    let cut = compose_within(head + 120, None, &rows, 0, &[], None);
    assert_eq!(recut_previews(&rows, &cut), want);
    let cut = compose_within(head + 20, None, &rows, 0, &[], None);
    assert!(recut_previews(&rows, &cut).is_empty(), "too short to count");
}

#[test]
fn a_match_that_is_not_in_the_text_is_named() {
    let preview = preview_with_matches("a short note", &["#5290".to_string()]);
    assert_eq!(preview, "a short note  _(holds `#5290`)_");
}
