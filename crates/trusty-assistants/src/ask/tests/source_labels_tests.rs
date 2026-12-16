//! Source labels must name a known source (#12860): the engine, with a
//! scripted model that labels an invented title, and the rule case by case.
//!
//! Test: this module IS the test surface.

use std::sync::Arc;

use serde_json::json;

use super::{Scripted, empty_servers, instance, text, tool_call};
use crate::ask::live_state::ToolCallRecord;
use crate::ask::okg_index::{TOP_K, seam};
use crate::ask::source_labels::{Knowledge, UserFigures, check, checked, conversation_note};
use crate::ask::{AskEngine, OKG_SEARCH_TOOL_NAME, Origin, ThreadRef, TurnLog, TurnRecord};
use crate::assistants::AssistantHome;

/// The title the model invented in the report.
const INVENTED: &str = "Juniper Orchard cost ledger addendum";

/// The correction, made in chat only.
const CORRECTION: &str = "Correction: use this newer April ledger addendum for the same \
                          24 sites: 1056 test credits. Revise the brief.";

/// The reply that labels the corrected figure with the invented title.
fn invented_reply() -> String {
    format!("44 test credits per site (1056 / 24).\n\nSource: {INVENTED}")
}

/// The note the invented label becomes after the correction.
fn credited_note() -> String {
    let credit = UserFigures {
        figures: vec!["1056".into()],
        correction: true,
    };
    conversation_note(INVENTED, Some(&credit))
}

/// The synthetic CTO fixture: one untitled ledger in the OKG, a titled
/// budget memo, and the first brief in the turn log.
fn ledger_home(tmp: &tempfile::TempDir) -> AssistantHome {
    let home = instance(tmp);
    let sources = home.okg_dir().join("sources");
    std::fs::create_dir_all(&sources).expect("sources dir");
    std::fs::write(
        sources.join("ledger.md"),
        "Fixture ledger. April expense: 936 test credits. Active sites: 24.\n",
    )
    .expect("write ledger");
    std::fs::write(
        home.okg_dir().join("memo.md"),
        "---\ntitle: Q3 Budget Memo\n---\n# Orchard Budget, Q3\n\nSpend 12 units.\n",
    )
    .expect("write memo");
    TurnLog::for_home(&home)
        .append(&TurnRecord::now(
            "Give the April cost per active site. Cite the source.",
            "39 test credits per site (936 / 24).\n\nSource: [ledger](sources/ledger.md)",
        ))
        .expect("seed turn");
    home
}

/// #13620: the knowledge a search returning every OKG file gives.
fn scan(home: &AssistantHome) -> Option<Knowledge> {
    let okg = home.okg_dir();
    Knowledge::of_files(&okg, &seam::okg_files(&okg))
}

/// Ask `question` with a model that plays `replies`, in `thread` if given.
async fn ask_with(
    home: &AssistantHome,
    tmp: &tempfile::TempDir,
    thread: Option<ThreadRef>,
    question: &str,
    replies: Vec<trusty_code::llm::ChatResponse>,
) -> String {
    AskEngine::new(home.clone(), Arc::new(Scripted::new(replies)))
        .with_mcp_config(empty_servers(tmp))
        .with_thread(thread)
        .ask(question)
        .await
        .expect("ask")
}

/// Ask `CORRECTION` with a model that searches the OKG, then answers `reply`.
async fn ask_correction(
    home: &AssistantHome,
    tmp: &tempfile::TempDir,
    thread: Option<ThreadRef>,
    reply: &str,
) -> String {
    let search = tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": "ledger" }));
    ask_with(home, tmp, thread, CORRECTION, vec![search, text(reply)]).await
}

/// A tool call record that succeeded or failed.
fn call(name: &str, server: &str, ok: bool, body: &str) -> ToolCallRecord {
    ToolCallRecord {
        name: name.into(),
        server: server.into(),
        ok,
        text: body.into(),
    }
}

#[tokio::test]
async fn an_invented_title_after_a_chat_correction_is_credited_to_the_user() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let answer = ask_correction(&home, &tmp, None, &invented_reply()).await;

    assert_eq!(
        answer,
        format!(
            "44 test credits per site (1056 / 24).\n\nSource: {}",
            credited_note()
        )
    );
    assert!(!answer.contains(&format!("Source: {INVENTED}")), "{answer}");
    assert!(
        answer.contains("the user's correction in this conversation, not a document, for 1056"),
        "{answer}"
    );
    // The log holds the checked answer, so a later turn never replays the title.
    let turns = TurnLog::for_home(&home).read().unwrap();
    assert_eq!(
        turns.last().map(|t| t.answer.as_str()),
        Some(answer.as_str())
    );
}

#[tokio::test]
async fn a_thread_ask_gets_the_same_check() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let thread = ThreadRef {
        origin: Origin::Architect,
        key: "ledger-brief".into(),
    };
    let answer = ask_correction(&home, &tmp, Some(thread), &invented_reply()).await;

    assert!(!answer.contains(&format!("Source: {INVENTED}")), "{answer}");
    assert!(answer.contains("this conversation"), "{answer}");
}

#[tokio::test]
async fn a_correct_label_reaches_the_user_byte_for_byte() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let reply = "39 test credits per site (936 / 24).\n\nSource: ledger";
    let answer = ask_correction(&home, &tmp, None, reply).await;

    assert_eq!(answer, reply);
}

#[test]
fn each_label_form_is_kept_or_replaced_by_the_rule() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let kb = scan(&home).expect("scan");
    let calendar = call(
        "mcp__gworkspace__manage_events",
        "gworkspace",
        true,
        "Board review, 09:00",
    );
    let failed = call("mcp__fixture__read", "fixture", false, INVENTED);
    let calls = [calendar, failed];
    let user = ["Revise the brief."];
    let kept = [
        // A titled document: heading, front-matter title, near misses.
        "Source: Orchard Budget, Q3",
        "Source: Q3 Budget Memo",
        "**Source:** q3 budget memo.",
        "Source: \"Q3 Budget Memo\" (ledger)",
        "- Sources: Q3-Budget memo, page 2",
        // The untitled fixture file by stem, file name and path.
        "Source: ledger",
        "Source: `ledger.md`",
        "Source: sources/ledger.md",
        // A URL, a successful live tool, the knowledge base itself.
        "Source: https://example.invalid/report",
        "Source: Google Calendar",
        "Source: gworkspace",
        "Source: knowledge base",
        // A label that already credits the conversation.
        "Source: this conversation",
        "Source: your correction above",
        // Not a label: prose, a table, a quote, a fence, an inline remark.
        "The source of the 1056 figure is the Juniper Orchard cost ledger addendum.",
        "| Source | Figure |\n|---|---|\n| Juniper Orchard cost ledger addendum | 1056 |",
        "> Source: Juniper Orchard cost ledger addendum",
        "```\nSource: Juniper Orchard cost ledger addendum\n```",
        "1056 credits (source: Juniper Orchard cost ledger addendum).",
        // No label at all.
        "44 test credits per site.",
    ];
    for answer in kept {
        assert_eq!(check(answer, &kb, &user, &calls), answer, "for {answer}");
    }
    let note = conversation_note(INVENTED, None);
    let replaced = [
        (format!("Source: {INVENTED}"), format!("Source: {note}")),
        (
            format!("* **Sources:** {INVENTED}."),
            format!("* **Sources:** {note}"),
        ),
        (
            format!("Source: `{INVENTED}`"),
            format!("Source: {}", conversation_note(INVENTED, None)),
        ),
    ];
    for (answer, want) in replaced {
        assert_eq!(check(&answer, &kb, &user, &calls), want, "for {answer}");
    }
}

#[test]
fn a_label_with_no_live_tool_is_not_kept_by_a_live_word() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let kb = scan(&home).expect("scan");
    let okg = call(
        OKG_SEARCH_TOOL_NAME,
        "builtin",
        true,
        "sources/ledger.md:1: x",
    );
    let answer = "Source: Google Calendar";

    assert_eq!(
        check(answer, &kb, &["When is the review?"], &[okg]),
        format!("Source: {}", conversation_note("Google Calendar", None))
    );
}

#[test]
fn a_checked_answer_is_unchanged_by_a_second_check() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let kb = scan(&home).expect("scan");
    let user = [CORRECTION];
    let once = check(&invented_reply(), &kb, &user, &[]).into_owned();
    assert!(once.contains(&credited_note()), "{once}");

    assert_eq!(check(&once, &kb, &user, &[]), once);
}

#[test]
fn a_figure_the_ledger_holds_is_not_credited_to_the_user() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let kb = scan(&home).expect("scan");
    // 936 is in the ledger file, so only the plain note applies.
    let answer = format!("936 credits.\n\nSource: {INVENTED}");

    assert_eq!(
        check(&answer, &kb, &["The ledger says 936?"], &[]),
        format!(
            "936 credits.\n\nSource: {}",
            conversation_note(INVENTED, None)
        )
    );
}

/// #13620: with the index unreachable no label is judged, and no folder is
/// read: the scan cap this replaces is gone with the walk.
#[tokio::test]
async fn a_refused_search_leaves_the_answer_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let okg = home.okg_dir();
    seam::bind(&okg, seam::Backend::Unreachable);
    let reply = invented_reply();

    let answer = checked(&reply, &home, CORRECTION, &[], &[]).await;
    assert_eq!(answer, reply);
    let counts = seam::counts(&okg);
    assert_eq!((counts.head_reads, counts.stats), (0, 0), "{counts:?}");
}

#[test]
fn a_label_holding_a_known_name_is_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let kb = scan(&home).expect("scan");
    let user = [CORRECTION];
    // #12860: a real title or file name with extra words is still that source.
    for answer in [
        "Source: the Q3 Budget Memo",
        "Source: Q3 Budget Memo v2",
        "Source: Q3 Budget Memo - Finance",
        "Source: ledger.md:3",
        "Source: ledger file",
    ] {
        assert_eq!(check(answer, &kb, &user, &[]), answer, "for {answer}");
    }
    // A title a successful tool returned, with a word added.
    let sheet = "Source: Q3 Budget spreadsheet";
    let read = call("mcp__fixture__read", "fixture", true, "Q3 Budget: 12 units");
    assert_eq!(check(sheet, &kb, &user, &[read]), sheet);
    assert_ne!(check(sheet, &kb, &user, &[]), sheet);
    // One word of a real name (`ledger`) inside four invented ones keeps nothing.
    assert_eq!(
        check(&invented_reply(), &kb, &user, &[]),
        format!(
            "44 test credits per site (1056 / 24).\n\nSource: {}",
            credited_note()
        )
    );
}

#[test]
fn list_items_under_a_sources_header_are_labels() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let kb = scan(&home).expect("scan");
    let user = ["Revise the brief."];
    let answer = format!(
        "44 credits.\n\n**Sources:**\n- Q3 Budget Memo\n- {INVENTED}\n* [ledger](sources/ledger.md)\n\
         1. https://example.invalid/report\n2) this conversation\n\nDone."
    );
    let want = format!(
        "44 credits.\n\n**Sources:**\n- Q3 Budget Memo\n- {}\n* [ledger](sources/ledger.md)\n\
         1. https://example.invalid/report\n2) this conversation\n\nDone.",
        conversation_note(INVENTED, None)
    );
    let once = check(&answer, &kb, &user, &[]).into_owned();
    assert_eq!(once, want);
    assert_eq!(check(&once, &kb, &user, &[]), once);

    let only = format!("Sources:\n- {INVENTED}");
    assert_eq!(
        check(&only, &kb, &user, &[]),
        format!("Sources:\n- {}", conversation_note(INVENTED, None))
    );
    let real = "Sources:\n- sources/ledger.md\n- Q3 Budget Memo";
    assert_eq!(check(real, &kb, &user, &[]), real);
}

#[test]
fn a_date_in_a_correction_is_not_a_figure() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let kb = scan(&home).expect("scan");
    let user = ["Correction: as of 2026-11-02 the total is 1,200."];
    let answer = format!("The total is 1,200 as of 2026-11-02.\n\nSource: {INVENTED}");
    let credit = UserFigures {
        figures: vec!["1200".into()],
        correction: true,
    };

    assert_eq!(
        check(&answer, &kb, &user, &[]),
        format!(
            "The total is 1,200 as of 2026-11-02.\n\nSource: {}",
            conversation_note(INVENTED, Some(&credit))
        )
    );
}

/// Sets `path`'s Unix mode bits.
#[cfg(unix)]
fn set_mode(path: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
}

#[cfg(unix)]
#[tokio::test]
async fn an_unreadable_knowledge_base_leaves_the_answer_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let parent = home.okg_dir().parent().expect("okg parent").to_path_buf();
    let reply = invented_reply();

    // #12860: the OKG cannot even be stat'ed, which is not "no OKG".
    // #13620: its index root cannot be confirmed, so the search is refused.
    set_mode(&parent, 0o000);
    let answer = checked(&reply, &home, CORRECTION, &[], &[]).await;
    set_mode(&parent, 0o755);

    assert_eq!(answer, reply);
}

#[cfg(unix)]
#[tokio::test]
async fn an_unreadable_markdown_file_leaves_the_answer_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let memo = home.okg_dir().join("memo.md");
    let reply = "Spend 12 units.\n\nSource: Q3 Budget Memo";

    // #12860: the memo's title `Q3 Budget Memo` cannot be read, so the label may be true.
    set_mode(&memo, 0o000);
    let scanned = scan(&home).is_none();
    let answer = checked(reply, &home, CORRECTION, &[], &[]).await;
    set_mode(&memo, 0o644);

    assert!(scanned, "a missed title is not a complete scan");
    assert_eq!(answer, reply);
}

#[cfg(unix)]
#[test]
fn an_unreadable_file_never_credits_a_figure_to_the_user() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    // #12860: not markdown, so the title scan does not read it and the scan stands.
    let locked = home.okg_dir().join("locked.txt");
    std::fs::write(&locked, "1056 credits\n").expect("write locked");
    set_mode(&locked, 0o000);
    let kb = scan(&home).expect("scan");

    let out = check(&invented_reply(), &kb, &[CORRECTION], &[]).into_owned();
    set_mode(&locked, 0o644);
    assert_eq!(
        out,
        format!(
            "44 test credits per site (1056 / 24).\n\nSource: {}",
            conversation_note(INVENTED, None)
        )
    );
}

#[test]
fn the_system_prompt_credits_a_correction_to_the_conversation() {
    let tmp = tempfile::tempdir().unwrap();
    let prompt = crate::ask::system_prompt(&instance(&tmp), "be brief");

    assert!(
        prompt.contains(
            "A fact the user stated or corrected in this conversation is credited to that \
             message, never to a document."
        ),
        "{prompt}"
    );
    assert!(
        prompt.contains("Name as a source only a document, file or URL a tool returned"),
        "{prompt}"
    );
}

/// #13620 H3: a label naming a real document of the index is kept when the
/// document ranks below the search's top hits: 60 files that hold the same
/// words rank above the titled memo, and the label still names it. An
/// invented label in the same OKG is still replaced.
#[tokio::test]
async fn a_label_naming_a_lower_ranked_document_is_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let home = ledger_home(&tmp);
    let okg = home.okg_dir();
    for i in 0..TOP_K + 10 {
        std::fs::write(
            okg.join(format!("aa-{i:02}.md")),
            format!("---\ntitle: Filler {i}\n---\nNotes on the Q3 budget memo and its 12 units.\n"),
        )
        .expect("write filler");
    }
    let reply = "Spend 12 units.\n\nSource: Q3 Budget Memo";

    let answer = checked(reply, &home, "What does the memo say?", &[], &[]).await;
    assert_eq!(answer, reply);
    let invented = invented_reply();
    let replaced = checked(&invented, &home, CORRECTION, &[], &[]).await;
    assert_eq!(
        replaced,
        format!(
            "44 test credits per site (1056 / 24).\n\nSource: {}",
            credited_note()
        )
    );
}
