//! Cited sources must exist (#12831): the engine, with a scripted model that
//! cites a missing file and one that does not, and the rule case by case.
//!
//! Test: this module IS the test surface.

use std::sync::Arc;

use serde_json::json;

use super::{Scripted, empty_servers, instance, text, tool_call};
use crate::ask::cited_sources::{check, checked, conversation_note};
use crate::ask::live_state::ToolCallRecord;
use crate::ask::{AskEngine, OKG_SEARCH_TOOL_NAME, TurnLog, TurnRecord};
use crate::assistants::AssistantHome;

/// The synthetic ledger; the only file in the OKG.
const LEDGER: &str = "sources/ledger.md";

/// The file the model invents after a chat-only correction.
const MISSING: &str = "sources/ledger-addendum.md";

/// The correction, made in chat only.
const CORRECTION: &str = "Correction: use this newer April ledger addendum for the same \
                          24 sites: 1056 test credits. Revise the brief.";

/// An instance whose OKG holds one ledger and whose turn log holds the first
/// brief, as the CTO fixture home did before the correction.
fn ledger_home(tmp: &tempfile::TempDir) -> AssistantHome {
    let home = instance(tmp);
    let sources = home.okg_dir().join("sources");
    std::fs::create_dir_all(&sources).expect("sources dir");
    std::fs::write(
        sources.join("ledger.md"),
        "Fixture ledger. April expense: 936 test credits. Active sites: 24.\n",
    )
    .expect("write ledger");
    TurnLog::for_home(&home)
        .append(&TurnRecord::now(
            "Give the April cost per active site. Cite the source.",
            &format!("39 test credits per site (936 / 24).\n\nSource: [ledger]({LEDGER})"),
        ))
        .expect("seed turn");
    home
}

/// Ask `CORRECTION` with a model that searches the OKG, then answers `reply`.
async fn ask_correction(home: &AssistantHome, tmp: &tempfile::TempDir, reply: &str) -> String {
    let search = tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": "ledger" }));
    ask_with(home, tmp, CORRECTION, vec![search, text(reply)]).await
}

/// Ask `question` with a model that plays `replies`.
async fn ask_with(
    home: &AssistantHome,
    tmp: &tempfile::TempDir,
    question: &str,
    replies: Vec<trusty_code::llm::ChatResponse>,
) -> String {
    AskEngine::new(home.clone(), Arc::new(Scripted::new(replies)))
        .with_mcp_config(empty_servers(tmp))
        .ask(question)
        .await
        .expect("ask")
}

#[tokio::test]
async fn a_chat_only_correction_never_cites_a_missing_file() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    // The wrong model: the correction is credited to a file that never existed.
    let reply = format!(
        "44 test credits per site (1056 / 24).\n\n\
         Source: [Juniper ledger addendum]({MISSING})\nEarlier figure: [ledger]({LEDGER})"
    );
    let answer = ask_correction(&home, &tmp, &reply).await;

    assert!(!answer.contains(&format!("]({MISSING})")), "{answer}");
    assert!(
        answer.contains(&format!("Source: {}", conversation_note(MISSING))),
        "{answer}"
    );
    assert!(answer.contains("this conversation"), "{answer}");
    // The real source is still cited, and the fact itself is kept.
    assert!(answer.contains(&format!("[ledger]({LEDGER})")), "{answer}");
    assert!(answer.contains("44 test credits per site"), "{answer}");
    // The log holds the checked answer, so a later turn never replays the path.
    let turns = TurnLog::for_home(&home).read().unwrap();
    assert_eq!(
        turns.last().map(|t| t.answer.as_str()),
        Some(answer.as_str())
    );
}

#[tokio::test]
async fn a_bare_path_to_a_missing_file_is_flagged() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let reply = format!("44 test credits per site.\n\nSource: `{MISSING}:2`.");
    let answer = ask_correction(&home, &tmp, &reply).await;

    assert_eq!(
        answer,
        format!(
            "44 test credits per site.\n\nSource: {}.",
            conversation_note(MISSING)
        )
    );
}

#[tokio::test]
async fn a_compliant_answer_is_returned_byte_for_byte() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let reply = format!(
        "44 test credits per site (1056 / 24). The 1056 figure came from this \
         conversation; the ledger ({LEDGER}:1) says 936.\n\nSource: [ledger]({LEDGER}), \
         `okg://izzie/{LEDGER}`, https://example.invalid/notes.md"
    );
    let answer = ask_correction(&home, &tmp, &reply).await;

    assert_eq!(answer, reply);
}

#[test]
fn each_citation_form_resolves_by_the_rule() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let okg = home.okg_dir().display().to_string();
    // A file outside the OKG that `..` would reach.
    std::fs::write(home.path().join("outside.md"), "x").expect("write outside");
    let read = vec!["notes/from-a-tool.md:3: a line a tool returned".to_string()];
    let flagged = |path: &str| format!("See {}.", conversation_note(path));
    let cases: Vec<(String, String)> = vec![
        // Resolves under the OKG, in every accepted form.
        (
            format!("See [x]({LEDGER}#L1)."),
            format!("See [x]({LEDGER}#L1)."),
        ),
        (
            format!("See {okg}/{LEDGER}."),
            format!("See {okg}/{LEDGER}."),
        ),
        (format!("See /{LEDGER}."), format!("See /{LEDGER}.")),
        (format!("See ./{LEDGER}."), format!("See ./{LEDGER}.")),
        // Resolves because a tool of this ask returned it.
        (
            "See notes/from-a-tool.md.".into(),
            "See notes/from-a-tool.md.".into(),
        ),
        // Not cited paths: a URL, no extension the OKG holds, no `/`.
        (
            "See [w](https://example.invalid/a.md).".into(),
            "See [w](https://example.invalid/a.md).".into(),
        ),
        (
            "See sources/budget.pdf.".into(),
            "See sources/budget.pdf.".into(),
        ),
        ("See addendum.md.".into(), "See addendum.md.".into()),
        // Does not resolve.
        (format!("See [x]({MISSING})."), flagged(MISSING)),
        (format!("See {MISSING}:4."), flagged(MISSING)),
        ("See ../outside.md.".into(), flagged("../outside.md")),
        (
            format!("See okg://another-assistant/{LEDGER}."),
            flagged(&format!("okg://another-assistant/{LEDGER}")),
        ),
    ];
    for (answer, want) in cases {
        assert_eq!(check(&answer, &home, &read), want, "for {answer}");
    }
}

// #12831 review round: the four findings, each with a model or answer that
// the 718166428f check got wrong.

#[tokio::test]
async fn a_path_the_user_typed_is_not_rewritten() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let question = format!("Does {MISSING} exist in your knowledge base?");
    let reply = format!("No, {MISSING} does not exist; only {LEDGER} does.");
    let search = tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": "addendum" }));
    let answer = ask_with(&home, &tmp, &question, vec![search, text(&reply)]).await;

    assert_eq!(answer, reply);
}

#[tokio::test]
async fn a_replayed_note_echoed_by_the_model_is_left_as_it_is() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let first = format!("44 test credits per site.\n\nSource: [addendum]({MISSING})");
    let checked = ask_correction(&home, &tmp, &first).await;
    assert!(checked.contains(&conversation_note(MISSING)), "{checked}");
    // The next turn replays the checked answer; the model repeats its note.
    let echo = format!("Still 44 per site. Source: {}.", conversation_note(MISSING));
    let answer = ask_with(&home, &tmp, "Repeat the brief.", vec![text(&echo)]).await;

    assert_eq!(answer, echo);
}

#[test]
fn a_checked_answer_is_unchanged_by_a_second_check() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let once = check(
        &format!("Source: [a]({MISSING}) and `{MISSING}`."),
        &home,
        &[],
    )
    .into_owned();
    assert!(once.contains(&conversation_note(MISSING)), "{once}");

    assert_eq!(check(&once, &home, &[]), once);
}

#[test]
fn a_fenced_code_block_is_left_untouched() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let answer =
        format!("Run this:\n\n```sh\ncat {MISSING}\n```\n\n~~~\nsee [x]({MISSING})\n~~~\nDone.");

    assert_eq!(check(&answer, &home, &[]), answer);
}

#[tokio::test]
async fn a_tool_error_that_echoes_the_path_does_not_make_it_real() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    // An unknown tool: its error result names the path, but nothing was read.
    let probe = tool_call(&format!("open {MISSING}"), json!({}));
    let reply = format!("44 per site.\n\nSource: [addendum]({MISSING})");
    let answer = ask_with(&home, &tmp, CORRECTION, vec![probe, text(&reply)]).await;

    assert!(!answer.contains(&format!("]({MISSING})")), "{answer}");
    assert!(answer.contains(&conversation_note(MISSING)), "{answer}");
}

#[test]
fn a_path_inside_a_longer_path_read_by_a_tool_is_not_real() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let read = vec!["old-sources/addendum.md:1: a line".to_string()];
    let answer = "See [x](sources/addendum.md).";

    assert_eq!(
        check(answer, &home, &read),
        format!("See {}.", conversation_note("sources/addendum.md"))
    );
}

// #12831 review round 2: a failed call of a registered tool is not evidence.

#[cfg(unix)]
#[tokio::test]
async fn a_registered_tool_error_that_echoes_the_path_does_not_make_it_real() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let failed =
        format!(r#""content":[{{"type":"text","text":"no such file {MISSING}"}}],"isError":true"#);
    let (toml, _calls) = super::live_state_tests::fixture_with(tmp.path(), Some(&failed));
    let reply = format!("44 per site.\n\nSource: [addendum]({MISSING})");
    let llm = Arc::new(Scripted::new(vec![
        tool_call("mcp__gworkspace__list_tasks", json!({})),
        text(&reply),
    ]));
    let engine = super::live_state_tests::ready(&home, &llm, &toml).await;
    let answer = engine.ask(CORRECTION).await.expect("ask");

    assert!(!answer.contains(&format!("]({MISSING})")), "{answer}");
    assert!(answer.contains(&conversation_note(MISSING)), "{answer}");
}

#[test]
fn a_failed_call_is_not_evidence_but_a_successful_one_is() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let call = |ok: bool| ToolCallRecord {
        name: "mcp__fixture__read".into(),
        server: "fixture".into(),
        ok,
        text: format!("no such file {MISSING}"),
    };
    let answer = format!("Source: [addendum]({MISSING})");

    assert_eq!(
        checked(&answer, &home, "Revise the brief.", &[call(false)]),
        format!("Source: {}", conversation_note(MISSING))
    );
    assert_eq!(
        checked(&answer, &home, "Revise the brief.", &[call(true)]),
        answer
    );
}

// #12795: a project file saved this turn is a real file, cited relative or absolute.

/// The doc id of the live run's save.
const SAVED_DOC: &str = "12795-save-check-doc-7cd33238";

/// A `save_markdown` record shaped as the gated project save answers.
fn project_save(ok: bool, root: &std::path::Path) -> ToolCallRecord {
    let path = root.join("media/docs").join(format!("{SAVED_DOC}.md"));
    let text = if ok {
        json!({
            "status": "saved",
            "doc_id": SAVED_DOC,
            "file": format!("{SAVED_DOC}.md"),
            "category": "docs",
            "path": path.display().to_string(),
            "bytes": 12,
            "sha256": "7cd33238",
        })
        .to_string()
    } else {
        format!(
            "save_markdown: not saved: `media/docs/{SAVED_DOC}.md` could not be created. \
             No file was written"
        )
    };
    ToolCallRecord {
        name: crate::ask::SAVE_MARKDOWN_TOOL_NAME.into(),
        server: crate::ask::live_state::BUILTIN_SERVER.into(),
        ok,
        text,
    }
}

#[test]
fn a_project_file_saved_this_turn_is_cited_without_a_note() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let saved = project_save(true, home.path());
    let relative = format!("media/docs/{SAVED_DOC}.md");
    let absolute = home.path().join(&relative).display().to_string();
    // The live run's form: the relative path, in backticks.
    let answer = format!("Saved at `{relative}`.\n\nFull path: {absolute}");

    let checked = checked(&answer, &home, "yes, save it", &[saved]);

    assert_eq!(checked, answer);
    assert!(!checked.contains("no file `"), "{checked}");
}

#[test]
fn a_media_path_not_saved_this_turn_still_gets_the_note() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let saved = format!("media/docs/{SAVED_DOC}.md");
    let other = "media/docs/never-saved-00000000.md";
    let answer = format!("Saved at `{other}`.");

    // Another file was saved this turn: its path does not cover this one.
    assert_eq!(
        checked(
            &answer,
            &home,
            "save it",
            &[project_save(true, home.path())]
        ),
        format!("Saved at {}.", conversation_note(other))
    );
    // A failed save that names the path is not evidence the file exists.
    let failed = format!("Saved at `{saved}`.");
    assert_eq!(
        checked(
            &failed,
            &home,
            "save it",
            &[project_save(false, home.path())]
        ),
        format!("Saved at {}.", conversation_note(&saved))
    );
}

// #12831: a duplicate-save refusal names a file that is on disk.

/// A failed `name` call answering `rel` is already saved, as the gated
/// project save words it.
fn already_saved_refusal(name: &str, rel: &str) -> ToolCallRecord {
    ToolCallRecord {
        name: name.into(),
        server: crate::ask::live_state::BUILTIN_SERVER.into(),
        ok: false,
        text: format!(
            "save_markdown: not saved: `{rel}` is already saved with this exact text. \
             Nothing was saved. No file was written"
        ),
    }
}

#[test]
fn an_already_saved_refusal_is_evidence_only_for_the_path_it_names() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let saved = format!("media/docs/{SAVED_DOC}.md");
    let refused = [already_saved_refusal(
        crate::ask::SAVE_MARKDOWN_TOOL_NAME,
        &saved,
    )];
    let cites = |path: &str| format!("That exact text is already at `{path}`.");
    let noted = |path: &str| format!("That exact text is already at {}.", conversation_note(path));

    // The refused save's own path is on disk: no note.
    let answer = cites(&saved);
    assert_eq!(checked(&answer, &home, "save it again", &refused), answer);
    // Another path the refusal does not name still gets the note.
    let other = "media/docs/never-saved-00000000.md";
    assert_eq!(
        checked(&cites(other), &home, "save it again", &refused),
        noted(other)
    );
    // The same words from another tool are not a save refusal.
    let foreign = [already_saved_refusal("mcp__notes__save", &saved)];
    assert_eq!(
        checked(&cites(&saved), &home, "save it again", &foreign),
        noted(&saved)
    );
}
