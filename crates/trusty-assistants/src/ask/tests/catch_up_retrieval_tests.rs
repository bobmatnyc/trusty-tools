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
