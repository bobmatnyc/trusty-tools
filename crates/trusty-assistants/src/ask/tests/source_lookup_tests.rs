//! Source lookup (#12841 round 3): the original Birch prompt searches the OKG
//! before a model that never searches, and an answer that ignores the source,
//! or follows a lookup that found nothing, never stands as built on it.
//!
//! Test: this module IS the test surface.

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use trusty_code::agent_loop::Transcript;
use trusty_code::mcp::McpToolSet;

use super::{Scripted, empty_servers, instance, text, tool_call};
use crate::ask::artifact_claims::CANNOT_SAVE;
use crate::ask::live_state;
use crate::ask::save_markdown::{NO_FILE_SAVED, settle_files};
use crate::ask::source_lookup::{
    Lookup, classify, named_source, not_found_note, not_found_reply, read, settle,
};
use crate::ask::{AskEngine, AskOrigin, OKG_SEARCH_TOOL_NAME, build_registry};
use crate::assistants::AssistantHome;

/// The UAT's original, unassisted canvas prompt (no tool named, no retry).
const BIRCH_PROMPT: &str = "Use the Birch meeting brief. Prepare an all-hands outline as an \
     editable test canvas for my review. Honor my latest edit and meeting goal. Give me the \
     canvas I can reopen. Do not send anything.";

/// The query the trigger builds from [`BIRCH_PROMPT`].
const BIRCH_QUERY: &str = "Birch meeting brief";

/// The goal and rehearsal the Birch outline must keep, and the item removed.
const BIRCH_GOAL: &str = "every team can name its release owner";
const BIRCH_REHEARSAL: &str = "next Friday's rehearsal";
const BIRCH_REMOVED: &str = "pinball demo";

/// The generic outline the UAT model returned without searching.
const GENERIC: &str = "Here's a suggested outline:\n\n1. Introduction\n2. Company Updates\n\
                       3. Department Updates\n4. Open Forum\n5. Closing Remarks";

/// The Birch brief, synthetic, as the UAT fixture held it.
fn birch_brief() -> String {
    format!(
        "Birch meeting | All-hands draft | Goal: {BIRCH_GOAL}. Agenda: ownership map, \
         optional {BIRCH_REMOVED}, release rehearsal. Owner edit: remove the optional demo. \
         Include {BIRCH_REHEARSAL}. Draft for review.\n"
    )
}

/// An instance whose OKG holds `files` under `sources/`.
fn home_with(tmp: &tempfile::TempDir, files: &[(&str, &str)]) -> AssistantHome {
    let home = instance(tmp);
    let sources = home.okg_dir().join("sources");
    std::fs::create_dir_all(&sources).expect("sources dir");
    for (name, body) in files {
        std::fs::write(sources.join(name), body).expect("write source");
    }
    home
}

/// The Birch brief and the unrelated Birch-named procurement note.
fn birch_home(tmp: &tempfile::TempDir) -> AssistantHome {
    home_with(
        tmp,
        &[
            ("meeting.md", &birch_brief()),
            (
                "other.md",
                "Birch search | Unrelated procurement project: tender code VIOLET-613.\n",
            ),
        ],
    )
}

/// Ask `question` once on `home` with a model that plays `replies`; the
/// answer and the model's requests.
async fn ask(
    home: &AssistantHome,
    tmp: &tempfile::TempDir,
    question: &str,
    replies: Vec<trusty_code::llm::ChatResponse>,
) -> (String, Vec<trusty_code::llm::ChatRequest>) {
    let llm = Arc::new(Scripted::new(replies));
    let answer = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(tmp))
        .ask(question)
        .await
        .expect("ask");
    (answer, llm.requests())
}

/// The tool results in the `n`th request, in order.
fn tool_results(requests: &[trusty_code::llm::ChatRequest], n: usize) -> Vec<String> {
    requests[n]
        .messages
        .iter()
        .filter(|m| m.role == "tool")
        .map(|m| m.content.clone().unwrap_or_default())
        .collect()
}

/// The trigger: a determiner, capitalised name words, document nouns.
#[test]
fn the_trigger_is_a_named_document_reference() {
    let cases: &[(&str, Option<&str>)] = &[
        (BIRCH_PROMPT, Some(BIRCH_QUERY)),
        ("Summarise my Q3 Planning notes.", Some("Q3 Planning notes")),
        (
            "Open the Juniper report draft",
            Some("Juniper report draft"),
        ),
        (
            "What did we decide in the Birch meeting today?",
            Some("Birch meeting"),
        ),
        ("What is the capital of France?", None),
        ("Give me three tips for a good all-hands meeting.", None),
        ("Draft an email to my boss about the budget.", None),
        ("Run list_tasks and show the Q3 numbers.", None),
    ];
    for (question, want) in cases {
        let got = named_source(question).map(|(query, _)| query);
        assert_eq!(got.as_deref(), *want, "for {question}");
    }
}

/// An outline built from the Birch brief: goal and rehearsal, no removed item.
fn birch_outline() -> String {
    format!(
        "# Birch all-hands\n\nGoal: {BIRCH_GOAL}.\n\nAgenda:\n1. Ownership map\n\
         2. Release rehearsal ({BIRCH_REHEARSAL})"
    )
}

/// Criterion 1: the original prompt and a model that makes no tool call. The
/// engine searches first, so the model's first request holds the brief, and
/// the outline the model builds from it is the answer.
#[tokio::test]
async fn the_birch_prompt_is_looked_up_before_a_model_that_never_searches() {
    let tmp = tempfile::tempdir().unwrap();
    let home = birch_home(&tmp);
    let outline = birch_outline();
    let (answer, requests) = ask(&home, &tmp, BIRCH_PROMPT, vec![text(&outline)]).await;

    assert_eq!(requests.len(), 1, "one model request");
    let read = tool_results(&requests, 0);
    assert_eq!(read.len(), 1, "one lookup before the model: {read:?}");
    assert!(read[0].contains(BIRCH_GOAL), "{read:?}");
    assert!(read[0].contains(BIRCH_REHEARSAL), "{read:?}");
    assert_eq!(answer, outline);
    assert!(!answer.contains(BIRCH_REMOVED), "{answer}");
}

/// Criterion 1: the lookup goes through the logged registry, so it is in the
/// shared tool-call log (#12830), with the query the trigger built.
#[tokio::test]
async fn the_lookup_is_recorded_in_the_tool_call_log() {
    let tmp = tempfile::tempdir().unwrap();
    let home = birch_home(&tmp);
    let tools = build_registry(&home, &McpToolSet::default(), AskOrigin::Cli, "ta-ask:test");
    let (registry, calls) = live_state::logged(tools.registry);
    let mut transcript = Transcript::seed("system", BIRCH_PROMPT);
    let bound = Duration::from_secs(10);
    let lookup = read(BIRCH_PROMPT, None, &[], &registry, &mut transcript, bound).await;

    let log = calls.snapshot();
    assert_eq!(log.len(), 1, "{log:?}");
    assert_eq!(log[0].name, OKG_SEARCH_TOOL_NAME);
    assert!(
        log[0].ok && log[0].text.contains(BIRCH_REHEARSAL),
        "{log:?}"
    );
    assert!(matches!(lookup, Lookup::Found { ref query, .. } if query == BIRCH_QUERY));
}

/// Criterion 1: a model that builds the outline from the looked-up brief and
/// offers to reopen it is returned as written: an offer is no claim.
#[tokio::test]
async fn an_answer_that_uses_the_source_is_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let home = birch_home(&tmp);
    let reply = format!("{}\n\nYou can reopen this in your editor.", birch_outline());
    let (answer, requests) = ask(&home, &tmp, BIRCH_PROMPT, vec![text(&reply)]).await;

    assert_eq!(tool_results(&requests, 0).len(), 1, "looked up first");
    assert_eq!(answer, reply);
}

/// #12841 option (b): after a lookup that found the source, a correct
/// paraphrase on a build request stands; it shares no wording with the
/// source, and the source is never quoted in its place.
#[tokio::test]
async fn a_paraphrase_of_a_found_source_is_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let home = birch_home(&tmp);
    let paraphrase = "Outline: show who owns each release, then rehearse on Friday.";
    let (answer, requests) = ask(&home, &tmp, BIRCH_PROMPT, vec![text(paraphrase)]).await;

    assert_eq!(tool_results(&requests, 0).len(), 1, "looked up first");
    assert_eq!(answer, paraphrase);
}

/// Criterion 2: a question that names no document gets no lookup, and its
/// answer is returned as the model wrote it.
#[tokio::test]
async fn a_plain_question_triggers_no_lookup() {
    let tmp = tempfile::tempdir().unwrap();
    let home = birch_home(&tmp);
    let question = "Give me three tips for a good all-hands meeting.";
    let (answer, requests) = ask(&home, &tmp, question, vec![text(GENERIC)]).await;

    assert!(tool_results(&requests, 0).is_empty(), "no lookup");
    assert_eq!(answer, GENERIC);
}

/// Criterion 2: a turn whose #12832 title read already searched the OKG gets
/// no second, duplicate lookup.
/// (A document title needs front matter, as ingest writes it.)
#[tokio::test]
async fn a_turn_that_already_searched_gets_no_second_lookup() {
    let tmp = tempfile::tempdir().unwrap();
    let home = home_with(
        &tmp,
        &[(
            "plan.md",
            "---\ntitle: plan\n---\n# Birch Planning notes\n\nGoal: ship the Birch rehearsal.\n",
        )],
    );
    let question = "Summarise the Birch Planning notes.";
    let reply = "Goal: ship the Birch rehearsal.";
    let (_, requests) = ask(&home, &tmp, question, vec![text(reply)]).await;

    let read = tool_results(&requests, 0);
    assert_eq!(read.len(), 1, "one search, the title read: {read:?}");
}

/// Criterion 3, the error arm (Fail-Open Check): a lookup that finds
/// nothing, or fails, replaces a generic outline with a plain not-found
/// reply; nothing stands as built from the source.
#[tokio::test]
async fn a_failed_or_empty_lookup_never_passes_a_generic_outline() {
    let tmp = tempfile::tempdir().unwrap();
    let home = home_with(&tmp, &[("other.md", "Quarterly procurement only.\n")]);
    let (answer, requests) = ask(&home, &tmp, BIRCH_PROMPT, vec![text(GENERIC)]).await;

    assert_eq!(tool_results(&requests, 0).len(), 1, "looked up first");
    assert_eq!(answer, not_found_reply(BIRCH_QUERY, None));

    let failed = classify(
        BIRCH_QUERY.into(),
        vec!["birch".into()],
        "okg_search failed: io",
        false,
    );
    assert_eq!(
        settle(GENERIC, &failed, BIRCH_PROMPT, &[]),
        not_found_reply(BIRCH_QUERY, Some("okg_search failed: io"))
    );
    let empty = classify(
        BIRCH_QUERY.into(),
        vec!["birch".into()],
        "no matches in this assistant's OKG",
        true,
    );
    assert_eq!(
        settle(GENERIC, &empty, BIRCH_PROMPT, &[]),
        not_found_reply(BIRCH_QUERY, None)
    );
}

/// A result is `Found` only when a hit line holds a name word: hits on other
/// files after a fewer-terms retry are not the named source.
#[test]
fn a_lookup_result_is_classified_by_its_hits() {
    let names = || vec!["birch".to_string()];
    let found = "sources/meeting.md:1: Birch meeting | Goal: x";
    let other = "note: no file holds all 3 terms; searched again with fewer terms\n\
                 sources/notes.md:4: the weekly meeting brief";
    assert!(matches!(
        classify(BIRCH_QUERY.into(), names(), found, true),
        Lookup::Found { .. }
    ));
    assert!(matches!(
        classify(BIRCH_QUERY.into(), names(), other, true),
        Lookup::NotFound { .. }
    ));
    let hits = vec!["Birch meeting | Goal: x".to_string()];
    let lookup = Lookup::Found {
        query: BIRCH_QUERY.into(),
        hits: hits.clone(),
        names: names(),
    };
    // #12841 option (b): a found source never replaces the answer.
    assert_eq!(settle(GENERIC, &lookup, BIRCH_PROMPT, &[]), GENERIC);
    assert_eq!(settle(GENERIC, &Lookup::None, BIRCH_PROMPT, &[]), GENERIC);
}

/// Round 2's Birch case through the engine: the model searches too, writes
/// the outline and claims a canvas; the claim goes, the outline stays.
#[tokio::test]
async fn when_the_birch_source_is_returned_the_answer_keeps_goal_and_rehearsal() {
    let tmp = tempfile::tempdir().unwrap();
    let home = birch_home(&tmp);
    let search = tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": "Birch" }));
    let outline = format!(
        "# Birch all-hands\n\nGoal: {BIRCH_GOAL}.\n\nAgenda:\n1. Ownership map\n\
         2. Release rehearsal ({BIRCH_REHEARSAL})"
    );
    let reply = format!("I created the canvas: [Birch canvas](sources/meeting.md).\n\n{outline}");
    let (answer, requests) = ask(&home, &tmp, BIRCH_PROMPT, vec![search, text(&reply)]).await;

    assert_eq!(
        tool_results(&requests, 1).len(),
        2,
        "engine lookup, then the model's"
    );
    assert_eq!(answer, format!("{CANNOT_SAVE}\n\n{outline}"));
    assert!(!answer.contains(BIRCH_REMOVED), "{answer}");
}

/// A home whose OKG holds the titled `Birch Planning notes` with `body`.
fn planning_home(tmp: &tempfile::TempDir, body: &str) -> AssistantHome {
    let doc = format!("---\ntitle: plan\n---\n# {PLANNING}\n\n{body}");
    home_with(tmp, &[("plan.md", &doc)])
}

/// The titled planning notes the #12832 title read finds.
const PLANNING: &str = "Birch Planning notes";

/// A build request on [`PLANNING`].
const PLANNING_ASK: &str = "Summarise the Birch Planning notes.";

/// #12841 review 5: an earlier failed title read (an oversize manuscript
/// and an unreadable file) is classified, not skipped: the not-found reply.
#[tokio::test]
async fn a_failed_title_read_gives_the_not_found_reply() {
    let tmp = tempfile::tempdir().unwrap();
    let home = planning_home(&tmp, &"The tide turned again.\n".repeat(50_000));
    std::fs::write(home.okg_dir().join("bad.md"), b"\xff\xfe not utf-8\n").unwrap();
    let (answer, _) = ask(&home, &tmp, PLANNING_ASK, vec![text(GENERIC)]).await;
    let refused = format!("I searched my knowledge base for \"{PLANNING}\" and the search failed");
    assert!(answer.starts_with(&refused), "{answer}");
    assert!(!answer.contains("Company Updates"), "{answer}");
}

/// #12841 option (b), F5: a failed title read is classified even when the
/// question's reference is not one [`named_source`] parses (a title-cased
/// name with no lowercase noun after it).
#[tokio::test]
async fn a_failed_read_of_an_unparsed_title_gives_the_not_found_reply() {
    let question = "Prepare an outline from the Birch Launch Plan";
    let title = "Birch Launch Plan";
    assert_eq!(named_source(question), None);
    let tmp = tempfile::tempdir().unwrap();
    let filler = "The tide turned again.\n".repeat(50_000);
    let doc = format!("---\ntitle: launch\n---\n# {title}\n\n{filler}");
    let home = home_with(&tmp, &[("launch.md", &doc)]);
    std::fs::write(home.okg_dir().join("bad.md"), b"\xff\xfe not utf-8\n").unwrap();
    let (answer, _) = ask(&home, &tmp, question, vec![text(GENERIC)]).await;
    let refused = format!("I searched my knowledge base for \"{title}\" and the search failed");
    assert!(answer.starts_with(&refused), "{answer}");
}

/// #12841 option (b), F8: a question about a named source that only asks
/// whether it is "ready to use" is no build request: its answer stands with
/// the not-found note.
#[tokio::test]
async fn a_readiness_question_is_not_a_build_request() {
    let tmp = tempfile::tempdir().unwrap();
    let home = home_with(&tmp, &[("other.md", "Quarterly procurement only.\n")]);
    let reply = "I could not check that.";
    let question = "Is the Birch meeting brief ready to use?";
    let (answer, _) = ask(&home, &tmp, question, vec![text(reply)]).await;
    let note = not_found_note(BIRCH_QUERY, None);
    assert_eq!(answer, format!("{reply}\n\n{note}"));
}

/// #12841 review 6: a question naming a file type, a weekday meeting or a
/// topic triggers no lookup and keeps its answer.
#[tokio::test]
async fn an_ordinary_ask_gets_no_lookup() {
    let tmp = tempfile::tempdir().unwrap();
    let home = birch_home(&tmp);
    let reply = "Here is what I can tell you.";
    let mut wrong = Vec::new();
    for question in [
        "Convert the JSON file to YAML",
        "Does that Python file compile?",
        "Explain the README file",
        "What should I prepare for this Monday meeting?",
        "Summarise the Slack thread about our Birch plan",
    ] {
        let (answer, requests) = ask(&home, &tmp, question, vec![text(reply)]).await;
        if !tool_results(&requests, 0).is_empty() || answer != reply {
            wrong.push((question, answer));
        }
    }
    assert!(wrong.is_empty(), "looked up or replaced: {wrong:#?}");
}

/// #12841 review 6: a question that names a source but builds nothing from
/// it keeps a paraphrase, and gets a one-line note when the source is not
/// found.
#[tokio::test]
async fn an_ordinary_ask_keeps_its_answer() {
    let tmp = tempfile::tempdir().unwrap();
    let home = birch_home(&tmp);
    let paraphrase = "Tuesday at 3pm in room 4";
    let (answer, requests) = ask(
        &home,
        &tmp,
        "When is the Birch meeting?",
        vec![text(paraphrase)],
    )
    .await;
    assert_eq!(tool_results(&requests, 0).len(), 1, "looked up");
    assert_eq!(answer, paraphrase);

    let (answer, _) = ask(
        &home,
        &tmp,
        "When is the Juniper meeting?",
        vec![text(paraphrase)],
    )
    .await;
    let note = not_found_note("Juniper meeting", None);
    assert_eq!(answer, format!("{paraphrase}\n\n{note}"));
}

/// #12841 delta critic: a title made only of document nouns ("Meeting
/// Notes") keeps its words as name words, so a found title read is `Found`
/// and a summary built from it stands.
#[tokio::test]
async fn a_title_of_only_document_nouns_is_found() {
    let tmp = tempfile::tempdir().unwrap();
    let doc = "---\ntitle: notes\n---\n# Meeting Notes\n\nGoal: ship the Birch rehearsal.\n";
    let home = home_with(&tmp, &[("notes.md", doc)]);
    let reply = "The notes set one goal: ship the Birch rehearsal.";
    let (answer, requests) = ask(
        &home,
        &tmp,
        "Summarize the meeting notes.",
        vec![text(reply)],
    )
    .await;

    assert_eq!(tool_results(&requests, 0).len(), 1, "the title read only");
    assert!(answer.starts_with(reply), "{answer}");
    assert!(!answer.contains("I searched my knowledge base"), "{answer}");
    assert!(!answer.contains("knowledge-base search"), "{answer}");
}

/// Why: #12832 (F4) — the engine's own `read_saved_markdown` record is not
/// other work by the model: a build request whose source is not found
/// settles as with no calls.
#[test]
fn the_engine_saved_file_read_is_not_the_models_work() {
    let lookup = Lookup::NotFound {
        query: BIRCH_QUERY.into(),
    };
    let read = live_state::ToolCallRecord {
        name: crate::ask::read_saved::READ_SAVED_MARKDOWN_TOOL_NAME.into(),
        server: live_state::BUILTIN_SERVER.into(),
        ok: true,
        text: "Saved file `article.md`".into(),
    };
    assert_eq!(
        settle(GENERIC, &lookup, BIRCH_PROMPT, &[read]),
        settle(GENERIC, &lookup, BIRCH_PROMPT, &[])
    );
}

// #13345: a failed or empty lookup never drops a save's reply.

/// A BUILD-verb question naming "the Q4 brief" (query `Q4 brief`).
const Q4_BUILD: &str = "Make the Q4 brief: 'hello 12831 refusal check'. Use category briefs.";

/// The query [`named_source`] builds from [`Q4_BUILD`].
const Q4_QUERY: &str = "Q4 brief";

/// The file an earlier turn saved, which the duplicate save names.
const Q4_SAVED: &str = "media/briefs/q4-brief-4b2457a1.md";

/// A refused `save_markdown` call: the text is already saved at `rel`.
fn duplicate_refusal(rel: &str) -> live_state::ToolCallRecord {
    live_state::ToolCallRecord {
        name: crate::ask::SAVE_MARKDOWN_TOOL_NAME.into(),
        server: live_state::BUILTIN_SERVER.into(),
        ok: false,
        text: format!(
            "save_markdown: not saved: `{rel}` is already saved with this exact text. \
             Nothing was saved. No file was written"
        ),
    }
}

/// The Failed and NotFound lookups of [`Q4_QUERY`], each with its error.
fn q4_lookups() -> [(Lookup, Option<&'static str>); 2] {
    let error = "okg_search failed: `okg` does not exist";
    [
        (
            Lookup::Failed {
                query: Q4_QUERY.into(),
                error: error.into(),
            },
            Some(error),
        ),
        (
            Lookup::NotFound {
                query: Q4_QUERY.into(),
            },
            None,
        ),
    ]
}

/// Why: #13345 — a build request whose lookup failed or found nothing, in a
/// turn whose duplicate save was refused, kept only the not-found reply; the
/// refusal and the existing path were lost. Fails before the fix: a refused
/// save is a failed call, so it did not stop the replacement.
#[test]
fn a_refused_save_keeps_its_reply_after_a_failed_or_empty_lookup() {
    assert_eq!(
        named_source(Q4_BUILD).map(|(q, _)| q).as_deref(),
        Some(Q4_QUERY)
    );
    let reply = format!(
        "The save was refused: that exact text under the title \"Q4 brief\" in `briefs` \
         already exists at `{Q4_SAVED}`."
    );
    let calls = [duplicate_refusal(Q4_SAVED)];
    for (lookup, error) in q4_lookups() {
        let settled = settle(&reply, &lookup, Q4_BUILD, &calls);
        assert_eq!(
            settled,
            format!("{reply}\n\n{}", not_found_note(Q4_QUERY, error)),
            "{lookup:?}"
        );
        assert!(settled.contains(&format!("`{Q4_SAVED}`")), "{settled}");
    }
}

/// Why: #13345 criterion 3 — with no save call the build request still gets
/// the not-found or failed reply, a failed non-save call included.
#[test]
fn a_build_request_with_no_save_still_gets_the_not_found_reply() {
    let failed_other = live_state::ToolCallRecord {
        name: "calendar".into(),
        server: live_state::BUILTIN_SERVER.into(),
        ok: false,
        text: "calendar: not connected".into(),
    };
    for (lookup, error) in q4_lookups() {
        for calls in [&[][..], std::slice::from_ref(&failed_other)] {
            assert_eq!(
                settle(GENERIC, &lookup, Q4_BUILD, calls),
                not_found_reply(Q4_QUERY, error),
                "{lookup:?}"
            );
        }
    }
}

/// The file the #13345 criterion 4 live run had saved, which its third ask's
/// duplicate save named.
const LIVE_SAVED: &str = "media/briefs/q4-brief-491bcbbc.md";

/// The live third ask's calls: a failed `okg_search`, then the duplicate
/// save of [`LIVE_SAVED`], refused.
fn live_refused_calls() -> [live_state::ToolCallRecord; 2] {
    let failed_search = live_state::ToolCallRecord {
        name: OKG_SEARCH_TOOL_NAME.into(),
        server: live_state::BUILTIN_SERVER.into(),
        ok: false,
        text: "okg_search failed: `okg` does not exist".into(),
    };
    [failed_search, duplicate_refusal(LIVE_SAVED)]
}

/// Why: #13345 criterion 4 live run at 968bb6e9a3 — the lookup note stood,
/// but `settle_files` replaced the model's refusal paragraph, whose wording
/// trips its save-claim check, with [`NO_FILE_SAVED`], losing the existing
/// path. Fails before the fix: no save succeeded, so every claim paragraph
/// was replaced. Runs the real chain: `settle`, `settle_files`, and the
/// turn's `settled_saves`.
#[test]
fn a_refused_duplicate_save_keeps_its_path_through_both_settles() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let reply = format!(
        "The brief was already saved earlier at `{LIVE_SAVED}`, so I did not save it again."
    );
    let calls = live_refused_calls();
    for (lookup, error) in q4_lookups() {
        let looked = settle(&reply, &lookup, Q4_BUILD, &calls);
        let settled = settle_files(&looked, &calls);
        let want = format!("{reply}\n\n{}", not_found_note(Q4_QUERY, error));
        assert_eq!(settled, want, "{lookup:?}");
        assert!(!settled.contains(NO_FILE_SAVED), "{settled}");
        let (turn, _) = crate::ask::turn_settle::settled_saves(
            &looked, Q4_BUILD, "", &home, &calls, true, false,
        );
        assert_eq!(turn, want, "{lookup:?}");
    }
}

/// Why: #13345 — the refused duplicate keeps only the paragraph citing its
/// existing file; a claim of a new save to another path, in its own
/// paragraph or beside the citation, is still replaced.
#[test]
fn a_new_save_claim_beside_a_refused_duplicate_is_still_replaced() {
    let calls = live_refused_calls();
    let refusal = format!("The brief is already saved at `{LIVE_SAVED}`; I did not save it again.");
    let other = "I saved a new copy to `media/briefs/q4-brief-v2.md`.";
    assert_eq!(
        settle_files(&format!("{refusal}\n\n{other}"), &calls),
        format!("{refusal}\n\n{NO_FILE_SAVED}")
    );
    let mixed =
        format!("The brief is already at `{LIVE_SAVED}`, so I saved a new copy to `q4-v2.md`.");
    assert_eq!(settle_files(&mixed, &calls), NO_FILE_SAVED);
    // With no refused save, the citation is a false claim too.
    assert_eq!(settle_files(&refusal, &calls[..1]), NO_FILE_SAVED);
}

/// Why: #13345 — a claim naming no file ("I saved the teaser") in a
/// paragraph citing the refused file is still a false new save. Fails before
/// the per-sentence check: the paragraph held the refused path and claimed no
/// other file name, so it was kept.
#[test]
fn a_noun_only_save_claim_beside_a_refused_duplicate_is_replaced() {
    let calls = live_refused_calls();
    let reply = format!("The article is already at `{LIVE_SAVED}`. I saved the teaser too.");
    assert_eq!(settle_files(&reply, &calls), NO_FILE_SAVED);
}

/// Why: #13345 — a file named before its save verb ("`x.md` has been saved")
/// beside the refused citation is still a false new save. Fails before the
/// per-sentence check: only names after a save verb were compared, so the
/// paragraph was kept.
#[test]
fn a_name_before_its_save_verb_beside_a_refused_duplicate_is_replaced() {
    let calls = live_refused_calls();
    let reply = format!(
        "The brief was already saved earlier at `{LIVE_SAVED}`, so I did not save it again. \
         `media/briefs/q4-teaser.md` has been saved."
    );
    assert_eq!(settle_files(&reply, &calls), NO_FILE_SAVED);
}
