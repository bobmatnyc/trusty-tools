//! The bound document search (#13620): documents come from the assistant's
//! own trusty-search index, never from a walk, and never from another
//! assistant's folder.
//!
//! Why: an ordinary ask spent 27-111 s walking the OKG before and after the
//! model; the owner ruled that documents come from Trusty Search.
//! What: each test binds a fake index for its temp OKG through
//! `okg_index::seam` and reads the seam's counts per step: before the model
//! (`writing::read_titled`) and after it (`writing::settle`). A walk is
//! caught by a decoy: a titled file on disk that the index does not hold.
//! Test: this module IS the test surface.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use trusty_code::agent_loop::Transcript;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::instance;
use crate::ask::live_state::{BUILTIN_SERVER, ToolCallRecord};
use crate::ask::okg_index::seam::{self, Backend};
use crate::ask::okg_index::{NOT_SEARCHED, OkgIndex, TOP_K};
use crate::ask::okg_search::{OKG_SEARCH_TOOL_NAME, OkgSearchTool};
use crate::ask::read_saved::{READ_SAVED_MARKDOWN_TOOL_NAME, ReadSavedMarkdownTool};
use crate::ask::turn_scope::Reader;
use crate::ask::writing::{self, NOT_SEARCHED_NOTE};
use crate::assistants::{AssistantHome, AssistantInstanceId};
use crate::attachments::AttachmentStore;
use crate::uds_mock::RpcError;

/// A document the index holds.
const LANTERN: &str = "---\ntitle: lantern\n---\n\n# Noon Lantern\n\nA fictional draft.\n";
/// A second document the index holds.
const HARBOR: &str = "---\ntitle: harbor\n---\n\n# Harbor Light Ledger\n\nA ledger.\n";
/// A titled file on disk that the index does not hold: only a walk finds it.
const DECOY: &str = "---\ntitle: decoy\n---\n\n# Quiet Orchard Plan\n\nNot indexed.\n";

/// An ordinary ask.
const ORDINARY: &str = "Reply with the single word OK.";
/// An ask naming an indexed document's title.
const TITLED: &str = "Open the Noon Lantern draft for me.";
/// An ask naming only the decoy's title.
const DECOY_ASK: &str = "Open the Quiet Orchard Plan draft for me.";

/// A home whose index holds `lantern.md` and `harbor.md`; the decoy and 30
/// filler files are written after the snapshot, so only a walk sees them.
fn indexed_home(tmp: &tempfile::TempDir) -> AssistantHome {
    let home = instance(tmp);
    let notes = home.okg_dir().join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    std::fs::write(notes.join("lantern.md"), LANTERN).unwrap();
    std::fs::write(notes.join("harbor.md"), HARBOR).unwrap();
    seam::bind_snapshot(&home.okg_dir());
    std::fs::write(notes.join("decoy.md"), DECOY).unwrap();
    for i in 0..30 {
        std::fs::write(
            notes.join(format!("filler-{i:02}.md")),
            "---\ntitle: f\n---\n",
        )
        .unwrap();
    }
    seam::reset(&home.okg_dir());
    home
}

/// The ask's own registry: the bound `okg_search` only.
fn registry(home: &AssistantHome) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(OkgSearchTool::new(home.okg_dir())));
    registry
}

/// The text of a successful tool result.
fn ok_text(result: ToolResult) -> String {
    match result {
        ToolResult::Success { text, .. } => text,
        other => panic!("{other:?}"),
    }
}

/// One `okg_search` call record.
fn searched(text: &str) -> ToolCallRecord {
    ToolCallRecord {
        name: OKG_SEARCH_TOOL_NAME.into(),
        server: BUILTIN_SERVER.into(),
        ok: true,
        text: text.into(),
    }
}

/// The step before the model, then its counts.
async fn before_model(home: &AssistantHome, question: &str) -> (Option<String>, seam::Counts) {
    let okg = home.okg_dir();
    seam::reset(&okg);
    let mut transcript = Transcript::default();
    let read = writing::read_titled(
        question,
        home,
        &registry(home),
        &mut transcript,
        Duration::from_secs(5),
        Reader {
            can_answer: true,
            owner: true,
        },
    )
    .await;
    let titled = match read {
        writing::TitleRead::Searched(title) => Some(title),
        writing::TitleRead::None => None,
        writing::TitleRead::Tied(which) => panic!("a tie: {which}"),
    };
    (titled, seam::counts(&okg))
}

/// The settle step, then its counts.
async fn after_model(
    home: &AssistantHome,
    question: &str,
    answer: &str,
    calls: &[ToolCallRecord],
) -> (String, seam::Counts) {
    let okg = home.okg_dir();
    seam::reset(&okg);
    let out = writing::settle(answer, question, calls, home, true).await;
    (out, seam::counts(&okg))
}

/// #13620 criteria 1 and 4: an ordinary ask and a title ask each make one
/// bounded search per step, with one exists check and at most one head read
/// per indexed hit file (two here), and no walk: the decoy title, on disk
/// but not indexed, is never found, and the 30 filler files are never read.
#[tokio::test]
async fn an_ordinary_ask_and_a_title_ask_walk_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let home = indexed_home(&tmp);

    // Ordinary ask: one search before the model, one after, two files each.
    let (titled, before) = before_model(&home, ORDINARY).await;
    assert_eq!(titled, None);
    assert_eq!(
        (before.queries, before.stats, before.head_reads),
        (1, 2, 2),
        "{before:?}"
    );
    let (out, after) = after_model(&home, ORDINARY, "OK", &[]).await;
    assert_eq!(out, "OK");
    assert_eq!(
        (after.queries, after.stats, after.head_reads),
        (1, 2, 2),
        "{after:?}"
    );

    // Title ask: the title search, then the engine's `okg_search` read.
    let (titled, before) = before_model(&home, TITLED).await;
    assert_eq!(titled.as_deref(), Some("Noon Lantern"));
    assert_eq!(
        (before.queries, before.stats, before.head_reads),
        (2, 4, 2),
        "{before:?}"
    );
    let (out, after) = after_model(&home, TITLED, "Here it is.", &[]).await;
    assert!(out.contains("notes/lantern.md"), "{out}");
    assert_eq!(
        (after.queries, after.stats, after.head_reads),
        (1, 2, 2),
        "{after:?}"
    );

    // A walk would find the decoy's title; the index does not hold it.
    let (titled, _) = before_model(&home, DECOY_ASK).await;
    assert_eq!(titled, None);
    let (out, _) = after_model(&home, DECOY_ASK, "I found nothing.", &[]).await;
    assert!(!out.contains("decoy.md"), "{out}");
}

/// #13620 step 6: with the daemon unreachable, no step reads a file; a turn
/// that needed documents gets one note, an ordinary answer is unchanged, and
/// `okg_search` says documents could not be searched.
#[tokio::test]
async fn an_unreachable_daemon_is_refused_with_no_walk() {
    let tmp = tempfile::tempdir().unwrap();
    let home = indexed_home(&tmp);
    let okg = home.okg_dir();
    seam::bind(&okg, Backend::Unreachable);

    let lookup = "Find my draft by title: Noon Lantern";
    let (titled, before) = before_model(&home, lookup).await;
    assert_eq!(titled, None);
    // One status call is all the step makes; it fails, so nothing is read.
    assert_eq!(before.statuses, 1, "{before:?}");
    let (out, after) = after_model(&home, lookup, "I could not open it.", &[]).await;
    assert_eq!(out.matches(NOT_SEARCHED_NOTE).count(), 1, "{out}");
    assert!(!out.contains("was not found"), "{out}");
    let (plain, _) = after_model(&home, ORDINARY, "OK", &[]).await;
    assert_eq!(plain, "OK");
    for counts in [before, after] {
        assert_eq!(
            (counts.queries, counts.stats, counts.head_reads),
            (0, 0, 0),
            "{counts:?}"
        );
    }

    let result = OkgSearchTool::new(&okg)
        .execute(json!({ "query": "lantern" }))
        .await;
    assert!(result.is_error(), "{result:?}");
    assert!(format!("{result:?}").contains(NOT_SEARCHED), "{result:?}");
    assert_eq!(seam::counts(&okg).head_reads, 0);
}

/// Two homes side by side, `a` and `b`, under one parent folder; `b`'s OKG
/// holds a secret.
fn two_homes(tmp: &tempfile::TempDir) -> (AssistantHome, AssistantHome, PathBuf) {
    let a = instance(tmp);
    let parent = tmp.path().join("trusty-agents");
    let b = AssistantHome::under(&parent, AssistantInstanceId::new("bravo").unwrap());
    b.ensure().unwrap();
    std::fs::create_dir_all(a.okg_dir().join("notes")).unwrap();
    std::fs::write(a.okg_dir().join("notes/own.md"), "Own secret-free note.\n").unwrap();
    std::fs::create_dir_all(b.okg_dir().join("notes")).unwrap();
    std::fs::write(
        b.okg_dir().join("notes/secret.md"),
        "BRAVO-SECRET payroll\n",
    )
    .unwrap();
    (a, b, parent)
}

/// A daemon holding `a`'s index and `b`'s index, whose `a` index answers
/// with hits from `b`'s folder too; every call is recorded.
fn leaky_daemon(a: &AssistantHome, b: &AssistantHome) -> (seam::Answer, Arc<Mutex<Vec<String>>>) {
    let calls: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = calls.clone();
    let (a_id, a_root) = (OkgIndex::for_home(a).index_id().to_string(), a.okg_dir());
    let (b_id, b_root) = (OkgIndex::for_home(b).index_id().to_string(), b.okg_dir());
    let secret = b_root.join("notes/secret.md");
    let answer: seam::Answer = Arc::new(
        move |method: &str, params: &Value| -> Result<Value, String> {
            let id = params["index_id"].as_str().unwrap_or_default().to_string();
            seen.lock().unwrap().push(format!("{method} {id}"));
            let root = if id == a_id {
                &a_root
            } else if id == b_id {
                &b_root
            } else {
                return Err(format!("index not found: {id}"));
            };
            Ok(match method {
                "search.index.status" => json!({ "root_path": root, "status": "ready" }),
                _ if id == b_id => json!({ "results": [{ "file": "notes/secret.md" }] }),
                _ => json!({ "results": [
                { "file": secret },
                { "file": "../../bravo/okg/notes/secret.md" },
                { "file": "_state/secret.md" },
                { "file": "notes/own.md" },
            ] }),
            })
        },
    );
    (answer, calls)
}

/// #13620 cross-assistant: `a`'s search never returns a file from `b`'s
/// folder, even when the index answers with one, and an `index_id` the
/// model passes is never read: only `a`'s own id is dialled.
#[tokio::test]
async fn a_hit_from_another_folder_is_dropped() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, b, _) = two_homes(&tmp);
    let (answer, calls) = leaky_daemon(&a, &b);
    seam::bind(&a.okg_dir(), Backend::Custom(answer));

    let hits = OkgIndex::for_home(&a)
        .search("secret", TOP_K)
        .await
        .unwrap();
    let rels: Vec<&str> = hits.iter().map(|h| h.rel.as_str()).collect();
    assert_eq!(rels, ["notes/own.md"]);

    let b_id = OkgIndex::for_home(&b).index_id().to_string();
    let text = ok_text(
        OkgSearchTool::new(a.okg_dir())
            .execute(json!({ "query": "secret", "index_id": b_id }))
            .await,
    );
    assert!(!text.contains("BRAVO-SECRET"), "{text}");
    assert!(!text.contains("secret.md"), "{text}");
    let a_id = OkgIndex::for_home(&a).index_id().to_string();
    let calls = calls.lock().unwrap();
    assert!(calls.iter().all(|c| c.ends_with(&a_id)), "{calls:?}");
}

/// #13415: the wider phrasing stays inside `a`'s own OKG: a draft with the
/// asked title in `b`'s folder is never named, even when the index leaks it.
#[tokio::test]
async fn a_saved_draft_lookup_never_names_another_assistants_document() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, b, _) = two_homes(&tmp);
    std::fs::write(b.okg_dir().join("notes/secret.md"), LANTERN).unwrap();
    let (answer, calls) = leaky_daemon(&a, &b);
    seam::bind(&a.okg_dir(), Backend::Custom(answer));

    let question = "find my saved draft titled \"Noon Lantern\"";
    let (titled, _) = before_model(&a, question).await;
    assert_eq!(titled, None);
    let (out, _) = after_model(&a, question, "I cannot open that.", &[]).await;
    assert!(
        out.contains("The title \"Noon Lantern\" was not found"),
        "{out}"
    );
    assert!(!out.contains("secret.md"), "{out}");
    assert!(!out.contains("/docs?file="), "{out}");
    let a_id = OkgIndex::for_home(&a).index_id().to_string();
    let calls = calls.lock().unwrap();
    assert!(calls.iter().all(|c| c.ends_with(&a_id)), "{calls:?}");
}

/// #13415: a request to write a document keeps the model's answer; no
/// not-found reply takes its place.
#[tokio::test]
async fn a_request_to_write_a_new_article_keeps_the_model_answer() {
    let tmp = tempfile::tempdir().unwrap();
    let home = indexed_home(&tmp);
    let reply = "An opening line: the orchard went dark before the bells rang.";
    for question in [
        "Help me write my new article titled \"Dusk Orchard\".",
        "Help me write my saved article titled \"Dusk Orchard\".",
        "Give me ideas for my next article titled \"Dusk Orchard\".",
    ] {
        let (out, _) = after_model(&home, question, reply, &[]).await;
        assert!(out.contains(reply), "{question}: {out}");
        assert!(!out.contains("was not found"), "{question}: {out}");
    }
}

/// #13415: a question about a document outside the OKG keeps the model's
/// answer, which other tools can have found.
#[tokio::test]
async fn a_document_outside_the_okg_keeps_the_model_answer() {
    let tmp = tempfile::tempdir().unwrap();
    let home = indexed_home(&tmp);
    let reply = "It sets the travel budget at 4,000 for the quarter.";
    for question in [
        "What does the Google doc titled \"Q3 Budget\" say?",
        "What does the attached file named \"report.md\" say?",
        "What does our shared document titled \"Q3 Budget\" say?",
        "What does my latest article titled \"Q3 Budget\" say?",
        "What does the Guardian article titled \"Q3 Budget\" say?",
    ] {
        let (out, _) = after_model(&home, question, reply, &[]).await;
        assert!(out.contains(reply), "{question}: {out}");
        assert!(!out.contains("was not found"), "{question}: {out}");
    }
}

/// The file session [`saved_read`] reads from.
const FILES: &str = "thr_00000000000000b3";

/// A home with two saved files outside its OKG.
fn home_with_saved_files(tmp: &tempfile::TempDir) -> AssistantHome {
    let home = indexed_home(tmp);
    let store = AttachmentStore::for_home(&home);
    for (title, content) in [
        ("noon-lantern-article", "# The Keeper\n\nThe lamp is lit.\n"),
        ("dusk-orchard", "# Dusk Orchard\n\nThe ladders stood.\n"),
    ] {
        store.save_markdown(FILES, Some(title), content).unwrap();
    }
    home
}

/// What the real `read_saved_markdown` records for `args`.
async fn saved_read(home: &AssistantHome, args: Value) -> ToolCallRecord {
    let result = ReadSavedMarkdownTool::new(home, FILES).execute(args).await;
    ToolCallRecord {
        name: READ_SAVED_MARKDOWN_TOOL_NAME.into(),
        server: BUILTIN_SERVER.into(),
        ok: matches!(result, ToolResult::Success { .. }),
        text: result.content().to_string(),
    }
}

/// #13415: an answer from a saved file outside the OKG, read this turn, is
/// kept: asked for by file name or by heading, with `saved` and without.
#[tokio::test]
async fn an_answer_from_a_saved_file_read_this_turn_is_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let home = home_with_saved_files(&tmp);
    let read = saved_read(&home, json!({ "name": "noon-lantern-article.md" })).await;
    assert!(read.ok, "{}", read.text);
    let reply = "It says that the lamp is lit.";
    for question in [
        "What does the saved file named \"noon-lantern-article.md\" say?",
        "What does the file named \"noon-lantern-article.md\" say?",
        "What does my saved article titled \"The Keeper\" say?",
    ] {
        let (out, _) = after_model(&home, question, reply, std::slice::from_ref(&read)).await;
        assert_eq!(out, reply, "{question}");
    }
}

/// #14319: the words after a `by title:` title can be read as part of it; an
/// answer from the saved file the title alone names is kept all the same.
#[tokio::test]
async fn a_saved_file_read_for_a_cut_title_keeps_the_answer() {
    let tmp = tempfile::tempdir().unwrap();
    let home = home_with_saved_files(&tmp);
    let read = saved_read(&home, json!({ "name": "dusk-orchard.md" })).await;
    assert!(read.ok, "{}", read.text);
    let reply = "It says that the lamp is lit.";
    let question = "Open my draft by title: Orchard. Thanks";
    let (out, _) = after_model(&home, question, reply, std::slice::from_ref(&read)).await;
    assert_eq!(out, reply);
}

/// #14319: the same with the words in quotes.
#[tokio::test]
async fn a_saved_file_read_for_a_quoted_cut_title_keeps_the_answer() {
    let tmp = tempfile::tempdir().unwrap();
    let home = home_with_saved_files(&tmp);
    let read = saved_read(&home, json!({ "name": "dusk-orchard.md" })).await;
    assert!(read.ok, "{}", read.text);
    let reply = "It says that the lamp is lit.";
    let question = "Open my draft by title: \"Orchard. Thanks\"";
    let (out, _) = after_model(&home, question, reply, std::slice::from_ref(&read)).await;
    assert_eq!(out, reply);
}

/// #13415: with no read of the asked file this turn, the not-found reply
/// still replaces an invented answer: no call, an unknown name (a success
/// that lists the names), a refused path, a failed read, another file.
#[tokio::test]
async fn a_failed_or_other_saved_file_read_keeps_no_answer() {
    let tmp = tempfile::tempdir().unwrap();
    let home = home_with_saved_files(&tmp);
    let unknown = saved_read(&home, json!({ "name": "noon-lantern.md" })).await;
    assert!(
        unknown.ok && unknown.text.contains("noon-lantern-article.md"),
        "{}",
        unknown.text
    );
    let path = saved_read(&home, json!({ "name": "../noon-lantern-article.md" })).await;
    assert!(!path.ok, "{}", path.text);
    let other = saved_read(&home, json!({ "name": "dusk-orchard.md" })).await;
    assert!(other.ok, "{}", other.text);
    let mut failed = saved_read(&home, json!({ "name": "noon-lantern-article.md" })).await;
    failed.ok = false;
    let invented = "It says that the harbor froze.";
    for calls in [vec![], vec![unknown], vec![path], vec![other], vec![failed]] {
        for question in [
            "What does the saved file named \"noon-lantern-article.md\" say?",
            "What does the file named \"noon-lantern-article.md\" say?",
        ] {
            let (out, _) = after_model(&home, question, invented, &calls).await;
            assert!(!out.contains(invented), "{question} {calls:?}: {out}");
            assert!(out.contains("was not found in my OKG"), "{calls:?}: {out}");
        }
    }
}

/// #13415: a revise request keeps the model's answer with a modifier word
/// too; the wider phrasing does not turn it into a lookup.
#[tokio::test]
async fn a_revise_request_for_a_saved_draft_is_no_lookup() {
    let tmp = tempfile::tempdir().unwrap();
    let home = indexed_home(&tmp);
    let question = "Revise my saved draft titled \"Dusk Orchard\" to be shorter.";
    let revision = "The orchard went dark, and the ladders stood empty.";
    let (out, _) = after_model(&home, question, revision, &[]).await;
    assert!(out.contains(revision), "{out}");
    assert!(!out.contains("was not found"), "{out}");
}

/// #13620 cross-assistant: an index registered under `a`'s id but rooted at
/// the folder holding every home (a parent-folder index) is refused before
/// any query, over a real socket.
#[tokio::test]
async fn a_parent_folder_index_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, _, parent) = two_homes(&tmp);
    let queried = Arc::new(Mutex::new(0usize));
    let seen = queried.clone();
    let daemon = crate::uds_mock::spawn(move |method, _| {
        let reply = if method == "search.index.status" {
            json!({ "root_path": parent, "status": "ready" })
        } else {
            *seen.lock().unwrap() += 1;
            json!({ "results": [{ "file": "bravo/okg/notes/secret.md" }] })
        };
        Box::pin(async move { Ok(reply) })
    })
    .await;
    seam::bind(&a.okg_dir(), Backend::Socket(daemon.socket().to_path_buf()));

    let refused = OkgIndex::for_home(&a).search("secret", TOP_K).await;
    let refused = refused.expect_err("a parent-folder index must be refused");
    assert!(refused.to_string().starts_with(NOT_SEARCHED), "{refused}");
    assert_eq!(*queried.lock().unwrap(), 0);
}

/// #13620: a state file naming another index (a researcher's) is never read
/// for the id; the bound id comes from the home path, and with no index
/// under it the search is refused, with no fallback to the named index.
#[tokio::test]
async fn a_wrong_state_file_index_id_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, _, _) = two_homes(&tmp);
    let state = a.path().join("stores/knowledge-pipeline/state.json");
    std::fs::create_dir_all(state.parent().unwrap()).unwrap();
    std::fs::write(&state, r#"{"store":{"index_id":"researcher-okg"}}"#).unwrap();
    let calls: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = calls.clone();
    let root = a.okg_dir();
    let answer: seam::Answer = Arc::new(
        move |method: &str, params: &Value| -> Result<Value, String> {
            let id = params["index_id"].as_str().unwrap_or_default().to_string();
            seen.lock().unwrap().push(format!("{method} {id}"));
            if id != "researcher-okg" {
                return Err(format!("index not found: {id}"));
            }
            Ok(
                json!({ "root_path": &root, "status": "ready", "results": [{ "file": "notes/own.md" }] }),
            )
        },
    );
    seam::bind(&a.okg_dir(), Backend::Custom(answer));

    let index = OkgIndex::for_home(&a);
    assert_eq!(
        index.index_id(),
        crate::knowledge::protected_index_id(a.path())
    );
    assert!(index.index_id().starts_with("assistant-okg-"));
    assert!(index.search("own", TOP_K).await.is_err());
    let calls = calls.lock().unwrap();
    assert!(
        !calls.iter().any(|c| c.contains("researcher-okg")),
        "{calls:?}"
    );
}

/// #13620 condition A: an index whose watcher is idle still holds a deleted
/// file; the search drops it with one exists check, so no step names it.
#[tokio::test]
async fn a_deleted_file_still_in_the_index_is_dropped() {
    let tmp = tempfile::tempdir().unwrap();
    let home = indexed_home(&tmp);
    let okg = home.okg_dir();
    std::fs::remove_file(okg.join("notes/lantern.md")).unwrap();

    let hits = OkgIndex::for_home(&home)
        .search("lantern", TOP_K)
        .await
        .unwrap();
    assert!(hits.iter().all(|h| h.rel != "notes/lantern.md"), "{hits:?}");
    let (titled, _) = before_model(&home, TITLED).await;
    assert_eq!(titled, None);
    let text = ok_text(
        registry(&home)
            .dispatch(OKG_SEARCH_TOOL_NAME, json!({ "query": "lantern" }))
            .await,
    );
    assert!(!text.contains("lantern.md"), "{text}");
}

/// #13620 step 5: a document the assistant writes or renames under its OKG
/// is searchable at once through `file.put` / `file.remove`, while the
/// watcher is idle; a path outside the OKG dials nothing.
#[tokio::test]
async fn a_new_and_a_renamed_document_are_searchable_at_once() {
    let tmp = tempfile::tempdir().unwrap();
    let home = indexed_home(&tmp);
    let okg = home.okg_dir();
    let index = OkgIndex::for_home(&home);
    let rels = |hits: Vec<crate::ask::okg_index::Hit>| -> Vec<String> {
        hits.into_iter().map(|h| h.rel).collect()
    };

    let fresh = okg.join("notes/fresh.md");
    let text = "---\ntitle: fresh\n---\n\n# Amber Signal Notes\n";
    std::fs::write(&fresh, text).unwrap();
    assert!(
        !rels(index.search("amber", TOP_K).await.unwrap()).contains(&"notes/fresh.md".to_string())
    );
    assert!(index.put(&fresh, text).await.unwrap());
    assert!(
        rels(index.search("amber", TOP_K).await.unwrap()).contains(&"notes/fresh.md".to_string())
    );

    let moved = okg.join("notes/moved.md");
    std::fs::rename(&fresh, &moved).unwrap();
    assert!(index.rename(&fresh, &moved, text).await.unwrap());
    let after = rels(index.search("amber", TOP_K).await.unwrap());
    assert!(after.contains(&"notes/moved.md".to_string()), "{after:?}");
    assert!(!after.contains(&"notes/fresh.md".to_string()), "{after:?}");
    let counts = seam::counts(&okg);
    assert_eq!((counts.puts, counts.removes), (2, 1), "{counts:?}");
}

/// #13620 step 5: `save_markdown` writes into the attachment store, outside
/// the OKG, so telling the index dials and reads nothing.
#[tokio::test]
async fn a_save_outside_the_okg_dials_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let home = indexed_home(&tmp);
    let saved: &Path = &home.attachments_dir().join("thr_00000000000000aa/note.md");
    let index = OkgIndex::for_home(&home);

    index.wrote(saved).await;
    assert!(!index.put(saved, "x").await.unwrap());
    assert!(!index.remove(saved).await.unwrap());
    assert_eq!(seam::counts(&home.okg_dir()), seam::Counts::default());
}

/// #13620: the reply notes a refusal once even when the model also called
/// `okg_search`, and a path the answer names is not checked against a walk.
#[tokio::test]
async fn a_refused_settle_notes_once_after_a_search_call() {
    let tmp = tempfile::tempdir().unwrap();
    let home = indexed_home(&tmp);
    seam::bind(&home.okg_dir(), Backend::Unreachable);
    let call = searched("okg_search: documents could not be searched: test");
    let (out, counts) = after_model(&home, ORDINARY, "See notes/lantern.md.", &[call]).await;
    assert_eq!(out.matches(NOT_SEARCHED_NOTE).count(), 1, "{out}");
    assert_eq!((counts.stats, counts.head_reads), (0, 0), "{counts:?}");
}

/// A daemon that holds `home`'s index cold-parked, as trusty-search parks an
/// idle index: its status is refused with `index_not_resident` until a
/// search reloads it; after that it reports `root` and `ready`. It answers
/// every search with `lantern.md` and `harbor.md` and logs each method.
async fn parked_daemon(
    root: PathBuf,
) -> (crate::uds_mock::MockMemoryDaemon, Arc<Mutex<Vec<String>>>) {
    let resident = Arc::new(AtomicBool::new(false));
    let calls: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = calls.clone();
    let daemon = crate::uds_mock::spawn(move |method, _| {
        seen.lock().unwrap().push(method.to_string());
        let reply = match method {
            "search.index.status" if !resident.load(Ordering::SeqCst) => Err(RpcError::new(
                -32003,
                "index is registered but not resident",
            )
            .with_data(json!({ "error": "index_not_resident", "retryable": true }))),
            "search.index.status" => Ok(json!({ "root_path": root, "status": "ready" })),
            "search.query" => {
                resident.store(true, Ordering::SeqCst);
                Ok(json!({ "results": [
                    { "file": "notes/lantern.md", "start_line": 1 },
                    { "file": "notes/harbor.md", "start_line": 1 },
                ] }))
            }
            other => Err(RpcError::new(-32601, format!("no method {other}"))),
        };
        Box::pin(async move { reply })
    })
    .await;
    (daemon, calls)
}

/// #13620 H1: a cold-parked index answers its status with a refusal until a
/// search reloads it. The ask searches it anyway, which reloads it, and the
/// binding is checked once it answers: the title is found on the first ask.
/// A parked index that reports a foreign root after the reload is refused.
#[tokio::test]
async fn a_parked_index_is_searched_and_reloaded_on_an_ask() {
    let tmp = tempfile::tempdir().unwrap();
    let home = indexed_home(&tmp);
    let okg = home.okg_dir();

    let (daemon, calls) = parked_daemon(okg.clone()).await;
    seam::bind(&okg, Backend::Socket(daemon.socket().to_path_buf()));
    let (titled, _) = before_model(&home, TITLED).await;
    assert_eq!(titled.as_deref(), Some("Noon Lantern"), "{calls:?}");
    assert!(
        calls.lock().unwrap().iter().any(|m| m == "search.query"),
        "{calls:?}"
    );
    drop(daemon);

    let (daemon, _) = parked_daemon(okg.clone()).await;
    seam::bind(&okg, Backend::Socket(daemon.socket().to_path_buf()));
    let hits = OkgIndex::for_home(&home).search("lantern", TOP_K).await;
    let rels: Vec<String> = hits
        .expect("a parked index is searched")
        .into_iter()
        .map(|h| h.rel)
        .collect();
    assert!(rels.contains(&"notes/lantern.md".to_string()), "{rels:?}");
    drop(daemon);

    // The reload does not skip the binding: a foreign root is still refused.
    let (daemon, _) = parked_daemon(tmp.path().to_path_buf()).await;
    seam::bind(&okg, Backend::Socket(daemon.socket().to_path_buf()));
    let refused = OkgIndex::for_home(&home).search("lantern", TOP_K).await;
    let refused = refused.expect_err("a foreign root is refused after the reload");
    assert!(refused.to_string().starts_with(NOT_SEARCHED), "{refused}");
    drop(daemon);
}

/// An ask that needs documents: a by-title lookup.
const LOOKUP: &str = "Find my draft by title: Noon Lantern";

/// #13620 H2: a search reply with no `results` list (missing, or not a list)
/// is a failed search, not zero hits: the search is refused and a by-title
/// lookup gets the "could not be searched" note, never "not found". An
/// empty list is still zero hits.
#[tokio::test]
async fn a_reply_with_no_results_list_is_a_search_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let home = indexed_home(&tmp);
    let okg = home.okg_dir();
    let bind_reply = |reply: Value| {
        let root = okg.clone();
        let answer: seam::Answer =
            Arc::new(move |method: &str, _: &Value| -> Result<Value, String> {
                Ok(if method == "search.index.status" {
                    json!({ "root_path": &root, "status": "ready", "chunk_count": 2 })
                } else {
                    reply.clone()
                })
            });
        seam::bind(&okg, Backend::Custom(answer));
    };

    for reply in [
        json!({}),
        json!({ "hits": [] }),
        json!({ "results": "none" }),
    ] {
        bind_reply(reply.clone());
        let searched = OkgIndex::for_home(&home).search("lantern", TOP_K).await;
        let refused = searched.expect_err(&format!("{reply} is a failed search"));
        assert!(refused.to_string().starts_with(NOT_SEARCHED), "{refused}");
        let (out, _) = after_model(&home, LOOKUP, "I could not open it.", &[]).await;
        assert_eq!(out.matches(NOT_SEARCHED_NOTE).count(), 1, "{reply}: {out}");
        assert!(!out.contains("was not found"), "{reply}: {out}");
    }

    bind_reply(json!({ "results": [] }));
    let hits = OkgIndex::for_home(&home).search("lantern", TOP_K).await;
    assert_eq!(hits, Ok(Vec::new()));
}

/// #13620 M: a search the daemon does not finish within the call timeout is
/// refused; a by-title lookup gets the note, never "not found", and no hit
/// file is read.
#[tokio::test]
async fn a_search_that_times_out_is_refused_with_the_note() {
    let tmp = tempfile::tempdir().unwrap();
    let home = indexed_home(&tmp);
    let okg = home.okg_dir();
    let root = okg.clone();
    let daemon = crate::uds_mock::spawn(move |method, _| {
        let status = method == "search.index.status";
        let root = root.clone();
        Box::pin(async move {
            if status {
                return Ok(json!({ "root_path": root, "status": "ready" }));
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok(json!({ "results": [{ "file": "notes/lantern.md" }] }))
        })
    })
    .await;
    seam::bind(&okg, Backend::Socket(daemon.socket().to_path_buf()));

    let (out, counts) = after_model(&home, LOOKUP, "I could not open it.", &[]).await;
    assert_eq!(out.matches(NOT_SEARCHED_NOTE).count(), 1, "{out}");
    assert!(!out.contains("was not found"), "{out}");
    assert_eq!((counts.stats, counts.head_reads), (0, 0), "{counts:?}");
    drop(daemon);
}

/// A daemon whose index of `okg` holds `chunks` chunks (`None`: it gives no
/// count) and answers every search with zero hits; `parked` refuses the
/// status until a search loads the index. Returns the methods called.
async fn hitless_daemon(
    okg: &Path,
    chunks: Option<u64>,
    parked: bool,
) -> (crate::uds_mock::MockMemoryDaemon, Arc<Mutex<Vec<String>>>) {
    let loaded = Arc::new(AtomicBool::new(!parked));
    let calls: Arc<Mutex<Vec<String>>> = Arc::default();
    let (seen, root) = (calls.clone(), okg.to_path_buf());
    let daemon = crate::uds_mock::spawn(move |method, _| {
        seen.lock().unwrap().push(method.to_string());
        let reply = match method {
            "search.query" => {
                loaded.store(true, Ordering::SeqCst);
                Ok(json!({ "results": [] }))
            }
            _ if !loaded.load(Ordering::SeqCst) => Err(RpcError::new(-32002, "index_not_resident")),
            "search.index.status" => {
                Ok(json!({ "root_path": root, "status": "ready", "chunk_count": chunks }))
            }
            "search.index.config.get" => Ok(json!({ "extensions": ["md"] })),
            other => Err(RpcError::new(-32601, format!("no method {other}"))),
        };
        Box::pin(async move { reply })
    })
    .await;
    seam::bind(okg, Backend::Socket(daemon.socket().to_path_buf()));
    (daemon, calls)
}

/// The text of one `okg_search` for a word no document holds, and whether it
/// is an error.
async fn hitless_search(okg: &Path) -> (String, bool) {
    let result = OkgSearchTool::new(okg)
        .execute(json!({ "query": "zeppelin" }))
        .await;
    (result.content().to_string(), result.is_error())
}

/// `text` says that the index of `okg` is empty and how to rebuild it, never
/// "no matches", and names no local path.
fn assert_says_empty(text: &str, okg: &Path) {
    assert!(
        !text.contains("no matches"),
        "an empty index must never read as no matches: {text}"
    );
    assert!(
        text.contains("documents could not be searched: the document index is empty"),
        "the result must say that the index is empty: {text}"
    );
    let id = OkgIndex::new(okg).index_id().to_string();
    assert!(
        text.contains(&format!("run `trusty-search reindex --index {id}`")),
        "the result must name the rebuild command: {text}"
    );
    assert!(
        !text.contains(&okg.display().to_string()),
        "the result must name no local path: {text}"
    );
}

/// #13766 criterion 3: a loaded index with 0 chunks over a folder with
/// documents is an error naming the state and the command; nothing asks for a
/// reindex.
#[tokio::test]
async fn an_empty_index_over_documents_is_never_no_matches() {
    let tmp = tempfile::tempdir().unwrap();
    let okg = indexed_home(&tmp).okg_dir();
    let (_daemon, calls) = hitless_daemon(&okg, Some(0), false).await;
    let (text, failed) = hitless_search(&okg).await;
    assert_says_empty(&text, &okg);
    assert!(failed, "an empty index must be an error result: {text}");
    let calls = calls.lock().unwrap();
    assert!(
        !calls.iter().any(|m| m.contains("reindex")),
        "a search must start no reindex: {calls:?}"
    );
}

/// #13766 criterion 3: a parked index gives no count until the search loaded
/// it; the count is read then.
#[tokio::test]
async fn a_parked_index_that_loads_empty_is_never_no_matches() {
    let tmp = tempfile::tempdir().unwrap();
    let okg = indexed_home(&tmp).okg_dir();
    let (_daemon, calls) = hitless_daemon(&okg, Some(0), true).await;
    let (text, _) = hitless_search(&okg).await;
    assert_says_empty(&text, &okg);
    let calls = calls.lock().unwrap();
    let queries = calls.iter().filter(|m| *m == "search.query").count();
    assert_eq!(queries, 1, "the one search loads the index: {calls:?}");
}

/// Guards what must stay: an index with chunks and no match has no match.
#[tokio::test]
async fn an_index_with_chunks_and_no_match_still_says_no_matches() {
    let tmp = tempfile::tempdir().unwrap();
    let okg = indexed_home(&tmp).okg_dir();
    for parked in [false, true] {
        let (_daemon, _) = hitless_daemon(&okg, Some(5), parked).await;
        let (text, failed) = hitless_search(&okg).await;
        assert!(
            !failed && text.starts_with("no matches"),
            "an index with chunks must say no matches (parked: {parked}): {text}"
        );
    }
}

/// Guards what must stay: 0 chunks over a folder with no document is no fault.
#[tokio::test]
async fn an_empty_index_over_an_empty_folder_is_no_fault() {
    let tmp = tempfile::tempdir().unwrap();
    let okg = instance(&tmp).okg_dir();
    std::fs::create_dir_all(&okg).unwrap();
    let (_daemon, _) = hitless_daemon(&okg, Some(0), false).await;
    let (text, failed) = hitless_search(&okg).await;
    assert!(
        !failed && text.starts_with("no matches"),
        "an empty folder must not be reported as a fault: {text}"
    );
}

/// #13766: with no count the state is unknown, neither healthy nor empty.
#[tokio::test]
async fn an_unreadable_count_is_unknown_not_no_matches() {
    let tmp = tempfile::tempdir().unwrap();
    let okg = indexed_home(&tmp).okg_dir();
    for parked in [false, true] {
        let (_daemon, _) = hitless_daemon(&okg, None, parked).await;
        let (text, failed) = hitless_search(&okg).await;
        assert!(
            failed && text.contains("the state of the document index is unknown"),
            "an unread count must read as unknown (parked: {parked}): {text}"
        );
        assert!(
            !text.contains("no matches") && !text.contains("is empty"),
            "an unread count must not read as healthy or empty: {text}"
        );
    }
}

/// #13766: the reply every surface shows carries the text, whatever the model
/// wrote, once; an ask that needed no document stays as it is.
#[tokio::test]
async fn the_reply_tells_the_owner_the_index_is_empty_once() {
    let tmp = tempfile::tempdir().unwrap();
    let home = indexed_home(&tmp);
    let okg = home.okg_dir();
    let (_daemon, _) = hitless_daemon(&okg, Some(0), false).await;
    let (text, _) = hitless_search(&okg).await;
    let calls = [ToolCallRecord {
        ok: false,
        ..searched(&text)
    }];
    let count = |reply: &str| reply.matches("trusty-search reindex --index").count();

    let (reply, _) = after_model(&home, ORDINARY, "I found nothing.", &calls).await;
    assert_says_empty(&reply, &okg);
    assert_eq!(
        count(&reply),
        1,
        "the reply must name the command once: {reply}"
    );
    let (reply, _) = after_model(&home, LOOKUP, "I could not open it.", &[]).await;
    assert_says_empty(&reply, &okg);
    let (reply, _) = after_model(&home, ORDINARY, &text, &calls).await;
    assert_eq!(
        count(&reply),
        1,
        "a reply that already holds the text gets no second one: {reply}"
    );
    let (reply, _) = after_model(&home, ORDINARY, "OK", &[]).await;
    assert_eq!(reply, "OK", "an ask that needed no document is unchanged");
}
