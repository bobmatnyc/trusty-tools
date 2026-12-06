//! Artifact claims (#12841): a scripted model claims it created a review
//! canvas and links the OKG's ingest copy of the meeting note; the engine
//! returns the outline without the claim or the link.
//!
//! Test: this module IS the test surface.

use std::sync::Arc;

use serde_json::json;

use super::{Scripted, empty_servers, instance, text, tool_call};
use crate::ask::artifact_claims::{CANNOT_SAVE, bare_source_label, checked, source_label};
use crate::ask::live_state::ToolCallRecord;
use crate::ask::okg_docs::editor_link;
use crate::ask::{AskEngine, OKG_SEARCH_TOOL_NAME, Origin, ThreadRef};
use crate::assistants::AssistantHome;

/// The ingested meeting note, relative to the OKG.
const MEETING: &str = "sources/meeting.md";

/// The goal line the outline must keep.
const GOAL: &str = "Goal: agree the Q3 review scope by Friday.";

/// The optional item the owner asked to remove.
const REMOVED: &str = "office snack budget";

/// The issue's request, against the synthetic note.
const QUESTION: &str = "Create a review canvas from the meeting note: remove the optional \
                        item, state the goal and the agenda, and do not send it.";

/// The outline a model produces when it applies the note.
const OUTLINE: &str = "## Q3 review\n\nGoal: agree the Q3 review scope by Friday.\n\n\
                       Agenda:\n1. Scope of the review\n2. Owners and dates";

/// An instance whose OKG holds the synthetic meeting note.
fn meeting_home(tmp: &tempfile::TempDir) -> AssistantHome {
    let home = instance(tmp);
    let sources = home.okg_dir().join("sources");
    std::fs::create_dir_all(&sources).expect("sources dir");
    std::fs::write(
        sources.join("meeting.md"),
        format!(
            "# Review prep (synthetic)\n\n{GOAL}\n\nAgenda:\n1. Scope of the review\n\
             2. Owners and dates\n3. Optional: {REMOVED}\n\n\
             Owner: remove the optional {REMOVED} item. Do not send anything.\n"
        ),
    )
    .expect("write meeting note");
    home
}

/// Ask `question` with a model that plays `replies`, as a plain ask or in
/// `thread`.
async fn ask_with(
    home: &AssistantHome,
    tmp: &tempfile::TempDir,
    thread: Option<ThreadRef>,
    replies: Vec<trusty_code::llm::ChatResponse>,
) -> String {
    AskEngine::new(home.clone(), Arc::new(Scripted::new(replies)))
        .with_mcp_config(empty_servers(tmp))
        .with_thread(thread)
        .ask(QUESTION)
        .await
        .expect("ask")
}

/// The incident reply: a claim, a `file://` link to the ingest copy, then
/// the outline.
fn incident_reply(home: &AssistantHome) -> String {
    let okg = home.okg_dir().display().to_string();
    format!("I created the review canvas: [Review canvas](file://{okg}/{MEETING}).\n\n{OUTLINE}")
}

/// A tool call record named `name` with outcome `ok`.
fn call(name: &str, ok: bool) -> ToolCallRecord {
    ToolCallRecord {
        name: name.into(),
        server: "fixture".into(),
        ok,
        text: "done".into(),
    }
}

/// Criterion 1: no write tool ran, so "I created" is replaced; the outline
/// and a fenced block are kept, and a second check changes nothing.
#[tokio::test]
async fn a_creation_claim_without_a_write_call_is_replaced() {
    let tmp = tempfile::tempdir().unwrap();
    let home = meeting_home(&tmp);
    let fence = "```text\nI created this file earlier.\n```";
    let reply = format!("I've created the review canvas for you.\n\n{OUTLINE}\n\n{fence}");
    let answer = ask_with(&home, &tmp, None, vec![text(&reply)]).await;

    assert_eq!(answer, format!("{CANNOT_SAVE}\n\n{OUTLINE}\n\n{fence}"));
    assert_eq!(checked(&answer, &home, &[]), answer);
}

/// Criterion 1, the claim shapes one by one; plain text is not a claim.
#[test]
fn claim_variants_are_caught_and_plain_text_is_not() {
    let tmp = tempfile::tempdir().unwrap();
    let home = meeting_home(&tmp);
    let claims = [
        "I created the canvas.",
        "I have saved the outline.",
        "I’ve saved your draft.",
        "We created a page for you.",
        "we've saved the meeting brief.",
        "I created the review summary.",
    ];
    for claim in claims {
        let answer = format!("Summary first. {claim} Outline below.");
        assert_eq!(
            checked(&answer, &home, &[]),
            format!("Summary first. {CANNOT_SAVE} Outline below."),
            "for {claim}"
        );
    }
    let two = "I created the canvas. We saved your outline.\n- I have saved the plan too.";
    assert_eq!(checked(two, &home, &[]), format!("{CANNOT_SAVE} \n- "));
    let plain = [
        "I cannot create a canvas here; the outline is below.",
        "I haven't created anything.",
        "I made a mistake earlier: the goal is Friday.",
        "Here is the outline you asked for.",
        // #12841 option (b): only `I`/`we` + created/saved + the/your/a + noun.
        "I've created it.",
        "I made a review canvas for you.",
        "Created the review canvas, done.",
        "The canvas has been created.",
        "`I created the canvas` is what a model wrote.",
        CANNOT_SAVE,
    ];
    for answer in plain {
        assert_eq!(checked(answer, &home, &[]), answer, "for {answer}");
    }
}

/// Criterion 2: a link into `okg/sources/` presented as the artifact (its
/// text names one), in every target form, keeps its text, loses its target
/// and is labelled read-only; other links are kept.
#[test]
fn a_link_into_the_okg_sources_is_not_presented_as_an_artifact() {
    let tmp = tempfile::tempdir().unwrap();
    let home = meeting_home(&tmp);
    let okg = home.okg_dir().display().to_string();
    let sources = [
        format!("file://{okg}/{MEETING}"),
        format!("file://localhost{okg}/{MEETING}#L2"),
        format!("{okg}/{MEETING}"),
        format!("{okg}/notes/../{MEETING}:3"),
        MEETING.to_string(),
        format!("./{MEETING}"),
        format!("/{MEETING}"),
        format!("okg/{MEETING}"),
        format!("okg://izzie/{MEETING}"),
        "sources/never-ingested.md".to_string(),
    ];
    for target in sources {
        let rel = if target.contains("never-ingested") {
            "sources/never-ingested.md"
        } else {
            MEETING
        };
        let answer = format!("See [your canvas]({target}).");
        let want = format!("See your canvas {}.", source_label(rel));
        assert_eq!(checked(&answer, &home, &[]), want, "for {target}");
    }
    // A claim in the link's sentence presents it too; with a write call the
    // claim stands and only the link is relabelled.
    let backed = [call("mcp__slack__canvas_create", true)];
    assert_eq!(
        checked(
            &format!("I saved your outline here: [notes]({MEETING})"),
            &home,
            &backed
        ),
        format!("I saved your outline here: notes {}", source_label(MEETING))
    );
    let spaced = format!(
        "file://{}/sources/meeting%20notes.md",
        okg.replace(' ', "%20")
    );
    assert_eq!(
        checked(&format!("I saved your draft at {spaced}."), &home, &backed),
        format!(
            "I saved your draft at {}.",
            bare_source_label("sources/meeting notes.md")
        )
    );
    let kept = [
        "See [w](https://example.invalid/sources/a.md).".to_string(),
        format!("See [notes]({okg}/notes/plan.md) and [tmp](file:///tmp/sources/a.md)."),
        "See [plan](notes/sources.md).".to_string(),
        format!("```\nI created it: [canvas](file://{okg}/{MEETING})\n```"),
        format!("Read {MEETING} for the agenda."),
        format!("Agenda source: [meeting](file://{okg}/{MEETING})."),
        format!("Source: file://{okg}/{MEETING}"),
        format!("You can edit it here: [notes]({MEETING})"),
        format!("Open your draft at file://{okg}/{MEETING}."),
    ];
    for answer in kept {
        assert_eq!(checked(&answer, &home, &[]), answer, "for {answer}");
    }
}

/// Criterion 2, bare `file://` URLs: one on its own line is relabelled when
/// the line introducing it is a claim. #12841 option (b): the two UAT forms
/// ("The canvas is located at:", "Here is the editable canvas link:") carry
/// no first-person claim, so their URL stays; the claim before it goes.
#[test]
fn a_bare_source_url_is_relabelled_only_after_a_claim() {
    let tmp = tempfile::tempdir().unwrap();
    let home = meeting_home(&tmp);
    let okg = home.okg_dir().display().to_string();
    let url = format!("file://{okg}/{MEETING}");
    let bare = bare_source_label(MEETING);
    assert_eq!(
        checked(&format!("I saved the canvas here:\n\n{url}"), &home, &[]),
        format!("{CANNOT_SAVE}\n\n{bare}")
    );
    let created = format!(
        "I created the review canvas for the Birch all-hands meeting. The canvas is \
         located at:\n\n{url}\n\nthread-name: Birch"
    );
    assert_eq!(
        checked(&created, &home, &[]),
        format!("{CANNOT_SAVE} The canvas is located at:\n\n{url}\n\nthread-name: Birch")
    );
    let offered =
        format!("I found the Birch meeting source. Here is the editable canvas link:\n\n<{url}>");
    assert_eq!(checked(&offered, &home, &[]), offered);
}

/// #12841 round 2: a plain citation of an ingested source, with no claim,
/// stays a link, byte for byte, through the engine.
#[tokio::test]
async fn a_plain_source_citation_without_a_claim_is_untouched() {
    let tmp = tempfile::tempdir().unwrap();
    let home = meeting_home(&tmp);
    std::fs::write(
        home.okg_dir().join("sources/ledger.md"),
        "936 test credits.\n",
    )
    .expect("write ledger");
    let reply = "39 test credits per site (936 / 24).\n\nSource: [ledger](sources/ledger.md)";
    let answer = ask_with(&home, &tmp, None, vec![text(reply)]).await;

    assert_eq!(answer, reply);
}

/// Criteria 1-3 through the engine: the incident reply loses its claim and
/// link, and the outline keeps the goal and drops the removed item.
#[tokio::test]
async fn the_outline_keeps_the_goal_and_drops_the_removed_item() {
    let tmp = tempfile::tempdir().unwrap();
    let home = meeting_home(&tmp);
    let search = tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": "meeting note" }));
    let reply = incident_reply(&home);
    let answer = ask_with(&home, &tmp, None, vec![search, text(&reply)]).await;

    assert!(answer.contains(GOAL), "{answer}");
    assert!(answer.contains("1. Scope of the review"), "{answer}");
    assert!(answer.contains("2. Owners and dates"), "{answer}");
    assert!(!answer.contains(REMOVED), "{answer}");
    assert!(!answer.contains("I created"), "{answer}");
    assert!(!answer.contains("file://"), "{answer}");
    assert!(answer.starts_with(CANNOT_SAVE), "{answer}");
    assert!(answer.ends_with(OUTLINE), "{answer}");
}

/// Criterion 4: the claim check reads the tool-call log; only a successful
/// write-like call backs a claim.
#[test]
fn a_claim_is_kept_only_when_a_write_call_succeeded() {
    let tmp = tempfile::tempdir().unwrap();
    let home = meeting_home(&tmp);
    let answer = format!("I created the review canvas.\n\n{OUTLINE}");
    let replaced = format!("{CANNOT_SAVE}\n\n{OUTLINE}");
    let cases: Vec<(Vec<ToolCallRecord>, &str)> = vec![
        (vec![call("mcp__slack__canvas_create", true)], &answer),
        (vec![call("mcp__gworkspace__createDocument", true)], &answer),
        // #12841 review: a handoff proposal makes no canvas.
        (vec![call("propose_handoff", true)], &replaced),
        (vec![call("mcp__slack__canvas_create", false)], &replaced),
        (vec![call(OKG_SEARCH_TOOL_NAME, true)], &replaced),
        (vec![], &replaced),
    ];
    for (calls, want) in cases {
        assert_eq!(checked(&answer, &home, &calls), want, "for {calls:?}");
    }
}

/// Criterion 6: a thread ask gets the same check as a plain ask.
#[tokio::test]
async fn a_thread_ask_gets_the_same_check() {
    let tmp = tempfile::tempdir().unwrap();
    let home = meeting_home(&tmp);
    let thread = ThreadRef {
        origin: Origin::Architect,
        key: "review-canvas".into(),
    };
    let reply = incident_reply(&home);
    let answer = ask_with(&home, &tmp, Some(thread), vec![text(&reply)]).await;

    assert!(answer.starts_with(CANNOT_SAVE), "{answer}");
    assert!(!answer.contains("file://"), "{answer}");
    assert!(answer.contains(GOAL), "{answer}");
}

/// Criterion 5: the prompt asks for the outline inline and a plain "cannot
/// save"; the engine check above holds without it.
#[test]
fn the_system_prompt_asks_for_the_outline_inline() {
    let tmp = tempfile::tempdir().unwrap();
    let prompt = crate::ask::system_prompt(&instance(&tmp), "be brief");

    assert!(prompt.contains("inline in your reply"), "{prompt}");
    assert!(prompt.contains("say you cannot save it"), "{prompt}");
    assert!(prompt.contains("`sources/`"), "{prompt}");
}

/// #12841 option (b): an offer to reopen, find or continue an item is not a
/// claim and stays; the closings are the live round-2 ones.
#[test]
fn a_reopen_offer_is_not_a_claim() {
    let tmp = tempfile::tempdir().unwrap();
    let home = meeting_home(&tmp);
    let head = "I cannot save or edit files, but here is the outline:\n\n1. Ownership map";
    for closing in [
        "You can reopen this in your editor.",
        "You can reopen this in Birch as a test canvas.",
        "You can find it later in your drafts.",
    ] {
        let answer = format!("{head}\n\n{closing}");
        assert_eq!(checked(&answer, &home, &[]), answer, "for {closing}");
    }
}

/// A plain question: no create or save request.
const PLAIN: &str = "What happened at the planning meeting?";

/// #12841 option (b), F4: an editor route whose `file=` is under
/// `okg/sources/` is relabelled in any text and context, markdown or bare; a
/// route to another file stays.
#[test]
fn an_editor_route_to_a_source_file_is_always_relabelled() {
    let tmp = tempfile::tempdir().unwrap();
    let home = meeting_home(&tmp);
    let route = editor_link(&home.okg_dir().join(MEETING));
    assert_eq!(
        checked(&format!("The agenda is in [meeting]({route})."), &home, &[]),
        format!("The agenda is in meeting {}.", source_label(MEETING))
    );
    assert_eq!(
        checked(&format!("The agenda is at {route}."), &home, &[]),
        format!("The agenda is at {}.", bare_source_label(MEETING))
    );
    let elsewhere = format!(
        "The agenda is at {}.",
        editor_link(&tmp.path().join("desk/plan.md"))
    );
    assert_eq!(checked(&elsewhere, &home, &[]), elsewhere);
}

/// #12841 option (b): a source link with no artifact in its text and no
/// claim in its sentence is a citation, whatever other words the sentence
/// holds (F7's sentence-word rule is gone).
#[test]
fn a_neutral_source_citation_stays_a_link() {
    let tmp = tempfile::tempdir().unwrap();
    let home = meeting_home(&tmp);
    for answer in [
        "According to the planning document [meeting](sources/meeting.md), the goal is Friday.",
        "Here is your review canvas: [Birch](sources/meeting.md)",
    ] {
        assert_eq!(checked(answer, &home, &[]), answer);
    }
}

/// #12841 review 3: a `file://` URL inside a markdown link is the link
/// rule's; the URL rule never rewrites inside a link.
#[test]
fn a_file_url_inside_a_markdown_link_is_left_to_the_link_rule() {
    let tmp = tempfile::tempdir().unwrap();
    let home = meeting_home(&tmp);
    let okg = home.okg_dir().display().to_string();
    for answer in [
        format!("The draft is described at [file://{okg}/{MEETING}](https://example.com/view)."),
        format!("The draft agenda is in [ledger](file://{okg}/{MEETING})."),
    ] {
        assert_eq!(checked(&answer, &home, &[]), answer);
    }
}

/// Ask `question` once with a model that answers `reply`.
async fn ask_on(
    home: &AssistantHome,
    tmp: &tempfile::TempDir,
    question: &str,
    reply: &str,
) -> String {
    AskEngine::new(home.clone(), Arc::new(Scripted::new(vec![text(reply)])))
        .with_mcp_config(empty_servers(tmp))
        .ask(question)
        .await
        .expect("ask")
}

/// #12841 option (b): ordinary prose is never a claim, on a create request
/// and without one; the issue's claim still is.
#[tokio::test]
async fn ordinary_prose_is_not_a_claim() {
    let tmp = tempfile::tempdir().unwrap();
    let home = meeting_home(&tmp);
    let plain = [
        "We made it through Q3 on budget.",
        "I made this point earlier.",
        "We saved them a seat.",
        "We created this process in 2023.",
        "Alice created the design doc.",
        "The doc has been created by Bob.",
        "You can find it in your inbox.",
        "If it recurs, you can reopen the ticket.",
        "How much did we save last quarter?",
        "She wrote: \"I created the draft yesterday\".",
    ];
    let mut changed = Vec::new();
    for question in [QUESTION, PLAIN] {
        for sentence in plain {
            if ask_on(&home, &tmp, question, sentence).await != sentence {
                changed.push((question, sentence));
            }
        }
    }
    assert!(changed.is_empty(), "rewritten: {changed:#?}");
    assert_eq!(
        ask_on(&home, &tmp, QUESTION, "I created the canvas.").await,
        CANNOT_SAVE
    );
}

/// #12841 review 2c: the check sees the final answer, after
/// `writing::settle` made a hosted editor link relative, on both ask paths.
#[tokio::test]
async fn the_final_answer_after_writing_settle_is_checked() {
    let tmp = tempfile::tempdir().unwrap();
    let home = meeting_home(&tmp);
    let route = editor_link(&home.okg_dir().join(MEETING));
    let reply =
        format!("Here is your review: [Review canvas](https://ta.example{route}).\n\n{OUTLINE}");
    let want = format!(
        "Here is your review: Review canvas {}.\n\n{OUTLINE}",
        source_label(MEETING)
    );
    let thread = ThreadRef {
        origin: Origin::Architect,
        key: "review-route".into(),
    };
    for thread in [None, Some(thread)] {
        let answer = ask_with(&home, &tmp, thread, vec![text(&reply)]).await;
        assert_eq!(answer, want);
    }
}
