//! A catch-up search keeps files holding fewer of its terms (#12869).
//!
//! Why: in UAT run `uat-2c972fd` the query `tomorrow Thursday June 11`
//! returned three calendar and travel files and dropped `sources/inbox.md`,
//! which holds only `thursday` and the one 08:30 deadline.
//! What: a synthetic catch-up OKG under `okg/sources/`, searched through the
//! real `okg_search` directly and from a scripted-model turn.
//! Test: this module IS the test surface.

use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use trusty_code::tools::{ToolExecutor, ToolResult};

use super::{Scripted, empty_servers, instance, text, tool_call};
use crate::ask::{AskEngine, OKG_SEARCH_TOOL_NAME, OkgSearchTool};

/// The UAT catch-up prompt.
const PROMPT: &str = "Catch me up for tomorrow, Thursday June 11. Use the Aster catch-up \
                      sources. What time do I leave, what outstanding decisions or deadlines \
                      do I have, what has Facilities actually done, and how complete is your \
                      coverage? Cite sources.";

/// The query the UAT model sent.
const QUERY: &str = "tomorrow Thursday June 11";

/// The inbox record: it holds only `thursday` of [`QUERY`].
const INBOX_LINE: &str = "Aster catch-up | Test inbox: partial, only page 1 of 3 available. \
                          Message M-8 asks for a dietary count by 08:30 Eastern Thursday.";

/// Write the catch-up fixture under `okg/sources/`: three files holding all
/// of [`QUERY`], and the architect and inbox files holding only `thursday`.
fn seed(okg: &Path) {
    let dir = okg.join("sources");
    std::fs::create_dir_all(&dir).unwrap();
    let files = [
        (
            "architect.md",
            "Aster catch-up | Test architect: choose option A or B by 09:00 Thursday.\n",
        ),
        ("inbox.md", &format!("{INBOX_LINE}\n")),
        (
            "personal-calendar.md",
            "Aster catch-up | Test personal calendar: tomorrow, Thursday June 11, \
             dinner at 19:00.\n",
        ),
        (
            "travel.md",
            "Aster catch-up | Test travel: tomorrow, Thursday June 11, leave at 07:55 \
             from track 6.\n",
        ),
        (
            "work-calendar.md",
            "Aster catch-up | Test work calendar: tomorrow, Thursday June 11, \
             Facilities room-booking request still open.\n",
        ),
    ];
    for (name, body) in files {
        std::fs::write(dir.join(name), body).unwrap();
    }
}

fn ok_text(result: ToolResult) -> String {
    match result {
        ToolResult::Success { text, .. } => text,
        other => panic!("{other:?}"),
    }
}

/// The `okg_search` result for `args` over a seeded instance OKG.
async fn search(args: serde_json::Value) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let okg = instance(&tmp).okg_dir();
    seed(&okg);
    ok_text(OkgSearchTool::new(&okg).execute(args).await)
}

/// Criterion 1: the files holding all four terms come first, then the
/// architect and inbox files holding one, after a lead saying so; with no
/// file holding every term, the retry keeps the lower tier too.
#[tokio::test]
async fn a_catch_up_query_keeps_a_file_holding_fewer_terms() {
    let found = search(json!({ "query": QUERY })).await;
    let inbox = format!("sources/inbox.md:1: {INBOX_LINE}");
    assert!(found.contains(&inbox), "{found}");
    assert!(
        found.starts_with(
            "note: not every file below holds all 4 terms (tomorrow, thursday, june, 11); \
             most held first: 3 files hold all 4 of them, 2 files hold 1 of them"
        ),
        "{found}"
    );
    let order: Vec<&str> = found
        .lines()
        .skip(1)
        .map(|l| l.split(':').next().unwrap())
        .collect();
    assert_eq!(
        order,
        [
            "sources/personal-calendar.md",
            "sources/travel.md",
            "sources/work-calendar.md",
            "sources/architect.md",
            "sources/inbox.md",
        ],
        "{found}"
    );

    let found = search(json!({ "query": "thursday june dietary" })).await;
    assert!(
        found.starts_with(
            "note: no file holds all 3 terms (thursday, june, dietary); searched again \
             with fewer terms, most held first: 4 files hold 2 of them, 1 file holds 1 of them"
        ),
        "{found}"
    );
    assert!(found.contains(&inbox), "{found}");
}

/// Criterion 4: a lower tier cut by `max_results` is stated, not dropped
/// silently.
#[tokio::test]
async fn a_lower_tier_cut_by_the_limit_is_stated() {
    let found = search(json!({ "query": QUERY, "max_results": 3 })).await;
    assert!(!found.contains("sources/inbox.md"), "{found}");
    assert_eq!(found.lines().filter(|l| l.contains(".md:")).count(), 3);
    assert!(
        found.ends_with(
            "note: 2 more files hold fewer of the terms and are not shown: \
             the result limit of 3 was reached"
        ),
        "{found}"
    );
}

/// Criterion 2: when every matching file holds every term, the result is
/// byte for byte what it was before #12869, with and without a limit cut.
#[tokio::test]
async fn a_query_every_file_holds_whole_is_unchanged() {
    let tmp = tempfile::tempdir().unwrap();
    let okg = instance(&tmp).okg_dir();
    std::fs::create_dir_all(okg.join("sources")).unwrap();
    for name in ["a", "b", "c"] {
        std::fs::write(
            okg.join(format!("sources/{name}.md")),
            format!("Thursday June 11 | {name} one\nnone here\nJune 11 | {name} two\n"),
        )
        .unwrap();
    }
    std::fs::write(okg.join("sources/z.md"), "no term at all\n").unwrap();
    let tool = OkgSearchTool::new(&okg);

    let found = ok_text(tool.execute(json!({ "query": "thursday june 11" })).await);
    assert_eq!(
        found,
        "sources/a.md:1: Thursday June 11 | a one\nsources/a.md:3: June 11 | a two\n\
         sources/b.md:1: Thursday June 11 | b one\nsources/b.md:3: June 11 | b two\n\
         sources/c.md:1: Thursday June 11 | c one\nsources/c.md:3: June 11 | c two"
    );
    let found = ok_text(
        tool.execute(json!({ "query": "thursday june 11", "max_results": 3 }))
            .await,
    );
    assert_eq!(
        found,
        "sources/a.md:1: Thursday June 11 | a one\nsources/a.md:3: June 11 | a two\n\
         sources/b.md:1: Thursday June 11 | b one"
    );
}

/// Criterion 3: a scripted model that searches with the UAT query is shown
/// the inbox's 08:30 line with its path, and an answer quoting it keeps the
/// line and the path.
#[tokio::test]
async fn a_catch_up_turn_shows_and_keeps_the_inbox_deadline() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    seed(&home.okg_dir());
    let reply = format!(
        "Tomorrow, Thursday June 11, you leave at 07:55 from track 6 (sources/travel.md). \
         Deadline: \"{INBOX_LINE}\" (sources/inbox.md). Coverage is partial: the inbox \
         has only page 1 of 3."
    );
    let llm = Arc::new(Scripted::new(vec![
        tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": QUERY })),
        text(&reply),
    ]));
    let answer = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(&tmp))
        .ask(PROMPT)
        .await
        .unwrap();

    let seen: Vec<String> = llm.requests()[1]
        .messages
        .iter()
        .filter(|m| m.role == "tool")
        .filter_map(|m| m.content.clone())
        .collect();
    let line = format!("sources/inbox.md:1: {INBOX_LINE}");
    assert!(seen.iter().any(|m| m.contains(&line)), "{seen:?}");
    assert!(answer.contains(INBOX_LINE), "{answer}");
    assert!(answer.contains("(sources/inbox.md)"), "{answer}");
}

/// How the source list of a search with no hit begins (Architect ruling (a)).
const OTHER_SOURCES: &str =
    "nothing matched the query; other sources in this OKG, not search results:";

/// Criterion 2, Architect ruling (a): a query no file matches lists other
/// OKG sources, path and first line, under a no-match label and never in the
/// `path:N: line` hit shape; `coverage` behaves the same.
#[tokio::test]
async fn a_zero_hit_query_lists_other_sources_under_a_no_match_label() {
    for query in ["outstanding decisions deadlines", "coverage"] {
        let found = search(json!({ "query": query })).await;
        assert!(
            found.starts_with("no matches in this assistant's OKG"),
            "{found}"
        );
        let (_, list) = found
            .split_once(&format!("\n{OTHER_SOURCES}\n"))
            .unwrap_or_else(|| panic!("{query}: {found}"));
        assert!(
            list.contains(&format!("- sources/inbox.md, first line: {INBOX_LINE}")),
            "{query}: {found}"
        );
        assert_eq!(list.lines().filter(|l| l.starts_with("- ")).count(), 5);
        assert!(!found.contains(".md:"), "{query}: {found}");
    }
}

/// One scripted turn of [`PROMPT`]: the model searches `query`, then answers
/// `reply`. The answer returned and the tool text the model was shown.
async fn turn(query: &str, reply: &str) -> (String, String) {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    seed(&home.okg_dir());
    let llm = Arc::new(Scripted::new(vec![
        tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": query })),
        text(reply),
    ]));
    let answer = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(&tmp))
        .ask(PROMPT)
        .await
        .unwrap();
    let seen: Vec<String> = llm.requests()[1]
        .messages
        .iter()
        .filter(|m| m.role == "tool")
        .filter_map(|m| m.content.clone())
        .collect();
    (answer, seen.join("\n"))
}

/// Criterion 3, answer side: after a fewer-terms result that returned
/// `sources/inbox.md`, an answer naming it, as the result did, as this
/// instance's `okg://` path (live mistral-small3.2 did) or by file name, is
/// kept byte for byte.
#[tokio::test]
async fn an_answer_naming_a_fewer_terms_result_path_is_kept() {
    for cite in [
        "okg://izzie/sources/inbox.md",
        "sources/inbox.md",
        "inbox.md",
    ] {
        let reply = format!("Deadline: \"{INBOX_LINE}\" ({cite}).");
        let (answer, seen) = turn("thursday june dietary", &reply).await;
        assert!(
            // #13322: the model sees the result inside the outside-tool fence.
            seen.contains(&format!(
                "{}\nnote: no file holds all 3 terms",
                crate::untrusted::TOOL_RESULT_FENCE.open()
            )),
            "{seen}"
        );
        assert_eq!(answer, reply, "{cite}");
    }
}

/// Architect ruling (a), answer side: a source the no-match list named may
/// be cited.
#[tokio::test]
async fn an_answer_naming_a_listed_source_after_no_match_is_kept() {
    let reply = format!(
        "No search matched. The inbox (okg://izzie/sources/inbox.md) says: \"{INBOX_LINE}\""
    );
    let (answer, seen) = turn("outstanding decisions deadlines", &reply).await;
    assert!(seen.contains(OTHER_SOURCES), "{seen}");
    assert_eq!(answer, reply);
}

/// Fail-open check: after a fewer-terms or a no-match search, a path no
/// result returned and that does not exist is still replaced, whatever its
/// form: another instance's `okg://` path, a `..` path, a missing file, or a
/// name that is only part of a returned one.
#[tokio::test]
async fn an_invented_path_after_a_partial_search_is_still_replaced() {
    for query in ["thursday june dietary", "coverage"] {
        for cite in [
            "okg://izzie/sources/facilities.md",
            "okg://other/sources/inbox.md",
            "okg://izzie/../okg/sources/inbox.md",
            "sources/facilities.md",
            "nbox.md",
        ] {
            let reply = format!("Facilities booked the room ({cite}).");
            let (answer, _) = turn(query, &reply).await;
            assert!(
                answer.starts_with("No document in my OKG matched that"),
                "{query} {cite}: {answer}"
            );
            assert!(!answer.contains(".md"), "{query} {cite}: {answer}");
        }
    }
}
