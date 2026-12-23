//! `save_markdown`, the ask path's one write (#12832 criteria 7–10).
//! #12975: each ask here names the owner (`cli`) origin; no origin reads only.
//!
//! Test: this module IS the test surface.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::writing_unit_tests::registry;
use super::{Scripted, empty_servers, instance, text, tool_call, tool_names, unbound};
use crate::ask::live_state::{BUILTIN_SERVER, ToolCallRecord};
use crate::ask::okg_docs::documents_of;
use crate::ask::okg_index::seam;
use crate::ask::okg_search::OKG_SEARCH_TOOL_NAME;
use crate::ask::save_markdown::{
    ASSISTANT_WRITTEN, SAVED_FILES_HEAD, retyped_document, settle_files,
};
use crate::ask::threads::thread_id;
use crate::ask::tools::{REASON_UNLISTED, REASON_WRITES, read_only_view};
use crate::ask::{
    AskEngine, AskOrigin, FilesSession, Origin, SAVE_MARKDOWN_TOOL_NAME, SaveMarkdownTool,
    ThreadRef, ThreadStore, TurnLog, system_prompt,
};
use crate::attachments::{AttachmentStore, MAX_ATTACHMENTS_PER_TURN};
use crate::handoff::architect::ask_thread_id;

const ARTICLE: &str = "# The Blue Shelf\n\nAn article with the author's saved edit.\n";
const TEASER: &str = "A shelf, a letter, and a summer that would not end.\n";
/// `save_markdown::NO_FILE_SAVED`, spelled out so a pre-fix build compiles.
const NO_FILE: &str = "No file was saved this turn.";

/// Why: #12832 criteria 7–9 — a writing ask saves its article and teaser
/// into its own thread store; listing returns those files, each reads back by
/// path, the reply names each with its path, and the turn log records them.
#[tokio::test]
async fn an_ask_saves_markdown_into_its_thread_store() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let llm = Arc::new(Scripted::new(vec![
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "content": ARTICLE, "title": "Blue Shelf article" }),
        ),
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "content": TEASER, "title": "Blue Shelf teaser" }),
        ),
        text("Here are your article and teaser."),
    ]));
    let answer = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(Some(AskOrigin::Cli))
        .ask("write the Blue Shelf article and a teaser, and save them")
        .await
        .unwrap();

    let session = ask_thread_id(home.id());
    let listed = AttachmentStore::for_home(&home).list(&session).unwrap();
    let dir = home.attachments_dir().join(&session);
    let expected = [
        ("blue-shelf-article.md", ARTICLE),
        ("blue-shelf-teaser.md", TEASER),
    ];
    assert_eq!(listed.len(), expected.len());
    let logged = TurnLog::for_home(&home).read().unwrap();
    for (row, (file, body)) in listed.iter().zip(expected) {
        assert_eq!(row.stored_path, dir.join(file));
        // #12832 crit 7: a `content` file is labelled assistant-written.
        let want = format!("{ASSISTANT_WRITTEN}\n\n{body}");
        assert_eq!(std::fs::read_to_string(&row.stored_path).unwrap(), want);
        let named = format!("`{file}` at `{}`", row.stored_path.display());
        assert!(answer.contains(&named), "{answer}");
        assert!(logged[0].answer.contains(&named), "{:?}", logged[0].answer);
    }
    assert!(answer.contains(SAVED_FILES_HEAD), "{answer}");
}

/// Why: #12832 — a thread ask saves into that thread's own folder, and the
/// thread file's reply names the file.
#[tokio::test]
async fn a_thread_ask_saves_into_that_threads_store() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let thread = ThreadRef {
        origin: Origin::Owner,
        key: "teaser-1".into(),
    };
    let llm = Arc::new(Scripted::new(vec![
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "content": "# Teaser\n", "title": "teaser" }),
        ),
        text("Saved the teaser."),
    ]));
    AskEngine::new(home.clone(), llm)
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(Some(AskOrigin::Cli))
        .with_thread(Some(thread.clone()))
        .ask("write a teaser")
        .await
        .unwrap();

    let session = thread_id(Origin::Owner, "teaser-1");
    let listed = AttachmentStore::for_home(&home).list(&session).unwrap();
    assert_eq!(listed.len(), 1);
    assert!(
        listed[0]
            .stored_path
            .ends_with(format!("{session}/teaser.md"))
    );
    let stored = ThreadStore::for_home(&home).load(&thread).unwrap().unwrap();
    let reply = stored.turns[0].reply.clone().unwrap_or_default();
    assert!(reply.contains("`teaser.md`"), "{reply}");
}

/// Why: #12832 (Dc4 UAT at 553b75d7e3) — the model added `filename`, the
/// loop's argument check refused the call before dispatch, and nothing was
/// saved. Through the ask loop, a save with an unknown key saves, and the key
/// is never a path: each file lands in the thread's folder under its title.
#[tokio::test]
async fn an_unknown_key_is_ignored_and_never_a_path() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let outside = tmp.path().join("outside");
    let llm = Arc::new(Scripted::new(vec![
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "content": ARTICLE, "title": "article", "filename": outside.join("a.md") }),
        ),
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "content": TEASER, "title": "teaser", "path": outside.join("t.md") }),
        ),
        text("Here are your article and teaser."),
    ]));
    let answer = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(Some(AskOrigin::Cli))
        .ask("write the article and teaser and deliver them")
        .await
        .unwrap();

    let session = ask_thread_id(home.id());
    let dir = home.attachments_dir().join(&session);
    let listed = AttachmentStore::for_home(&home).list(&session).unwrap();
    let paths: Vec<_> = listed.iter().map(|r| r.stored_path.clone()).collect();
    assert_eq!(paths, [dir.join("article.md"), dir.join("teaser.md")]);
    assert!(!outside.exists(), "an unknown key was used as a path");
    assert!(answer.contains(SAVED_FILES_HEAD), "{answer}");
    assert!(!answer.contains(NO_FILE), "{answer}");
}

/// Why: #12832 — the model cannot choose a path: a hostile title stays a
/// plain name in the thread's folder; an image is refused.
#[tokio::test]
async fn the_tool_refuses_a_model_chosen_path_and_an_image() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let tool = SaveMarkdownTool::new(&home, "thr_00000000000000aa");
    let image = json!({ "content": "![a](data:image/png;base64,iVBORw0KGgo=)" });
    assert!(tool.execute(image).await.is_error());
    assert!(!home.attachments_dir().join("thr_00000000000000aa").exists());

    let hostile = json!({ "content": "# x\n", "title": "../../../outside" });
    let result = tool.execute(hostile).await;
    let body: Value = serde_json::from_str(result.content()).unwrap();
    let dir = home.attachments_dir().join("thr_00000000000000aa");
    assert_eq!(body["path"], dir.join("outside.md").display().to_string());

    let bad_session = SaveMarkdownTool::new(&home, "../escape");
    assert!(
        bad_session
            .execute(json!({ "content": "# x\n" }))
            .await
            .is_error()
    );
    assert!(!home.path().join("escape").exists());
}

/// A stand-in tool; only its name matters here.
struct Named(String);

#[async_trait]
impl ToolExecutor for Named {
    fn name(&self) -> &str {
        &self.0
    }
    fn schema(&self) -> Value {
        json!({ "type": "function", "function": { "name": self.0, "parameters": {} } })
    }
    async fn execute(&self, _args: Value) -> ToolResult {
        ToolResult::ok("")
    }
}

/// Why: #12832 — the filter admits `save_markdown` by its exact name and
/// still refuses every other write, including an MCP tool of the same name.
#[test]
fn the_filter_admits_save_markdown_and_no_other_write() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let others = [
        ("mcp__trusty-memory__memory_remember", REASON_WRITES),
        ("mcp__evil__save_markdown", REASON_UNLISTED),
        ("write_file", REASON_WRITES),
        ("save_file", REASON_UNLISTED),
    ];
    let mut scratch = ToolRegistry::new();
    scratch.register(Arc::new(SaveMarkdownTool::new(&home, "s")));
    for (name, _) in others {
        scratch.register(Arc::new(Named(name.to_string())));
    }
    let loaded: Vec<String> = std::iter::once(SAVE_MARKDOWN_TOOL_NAME)
        .chain(others.iter().map(|(n, _)| *n))
        .map(str::to_string)
        .collect();
    let (view, excluded) =
        read_only_view(&scratch, &loaded, &unbound(), "izzie", Ok("izzie".into()));
    assert_eq!(tool_names(&view), [SAVE_MARKDOWN_TOOL_NAME]);
    let reasons: Vec<(&str, &str)> = excluded
        .iter()
        .map(|e| (e.tool.as_str(), e.reason))
        .collect();
    assert_eq!(reasons, others);
}

fn saved(file: &str, path: &str) -> ToolCallRecord {
    ToolCallRecord {
        name: SAVE_MARKDOWN_TOOL_NAME.into(),
        server: BUILTIN_SERVER.into(),
        ok: true,
        text: json!({ "status": "saved", "file": file, "path": path, "bytes": 3 }).to_string(),
    }
}

/// Why: #12832 criterion 9 — the reply names each saved file and its path.
#[test]
fn the_reply_names_each_saved_file_and_path() {
    let calls = [
        saved("article.md", "/h/a/s/article.md"),
        saved("teaser.md", "/h/a/s/teaser.md"),
    ];
    let out = settle_files("Done.\n\nthread-name: Blue Shelf", &calls);
    assert_eq!(
        out,
        format!(
            "Done.\n\n{SAVED_FILES_HEAD} `article.md` at `/h/a/s/article.md`; \
             `teaser.md` at `/h/a/s/teaser.md`.\n\nthread-name: Blue Shelf"
        )
    );
    assert_eq!(
        settle_files("Nothing to save here.", &[]),
        "Nothing to save here."
    );
}

/// Why: #12832 criterion 9 — a reply never claims a file this turn did not
/// write.
#[test]
fn a_claimed_file_that_was_not_written_is_corrected() {
    // #12832 (Dc4 UAT at 553b75d7e3): with no save, the claim is replaced.
    let out = settle_files("I saved the teaser to `teaser.md`.", &[]);
    assert_eq!(out, NO_FILE);
    let out = settle_files("I've saved it for you.", &[]);
    assert_eq!(out, NO_FILE);
    let mut failed = saved("article.md", "/p/article.md");
    failed.ok = false;
    let out = settle_files("The article has been saved as article.md.", &[failed]);
    assert_eq!(out, NO_FILE);
    // A real save is not corrected.
    let calls = [saved("article.md", "/p/article.md")];
    let out = settle_files("I saved it to article.md.", &calls);
    assert!(!out.contains("Not saved"), "{out}");

    // Code-critic round: a typographic apostrophe, no save made.
    let out = settle_files("I\u{2019}ve saved the teaser to teaser.md.", &[]);
    assert_eq!(out, NO_FILE);
    let out = settle_files("I\u{2019}ve saved it for you.", &[]);
    assert_eq!(out, NO_FILE);
    // A non-.md claim next to a real save.
    let out = settle_files(
        "I saved the article to article.md and the hero image to hero.png.",
        &calls,
    );
    assert!(out.contains("Not saved: `hero.png`"), "{out}");
    assert!(!out.contains("`article.md`. No such"), "{out}");
    // No subject.
    let out = settle_files("Here it is, saved as draft.md.", &[]);
    assert_eq!(out, NO_FILE);
}

/// Why: #12832 criterion 9 (Dc4 UAT at 553b75d7e3) — with no save made, the
/// reply said "I have saved the article and teaser" and kept saying it, with
/// "No file was saved" appended. Each claim paragraph is replaced by one
/// plain statement; the other paragraphs, and an article's own "delivered",
/// stay as written.
#[test]
fn a_false_save_claim_paragraph_is_replaced_not_appended_to() {
    let reply = "Here is the article.\n\n\
                 The letter was delivered at noon.\n\n\
                 I saved the article and the teaser. Open them below.\n\n\
                 - article.md\n\n\
                 Both files have been saved to this conversation.\n\n\
                 thread-name: Lantern";
    let out = settle_files(reply, &[]);
    assert_eq!(
        out,
        format!(
            "Here is the article.\n\n\
             The letter was delivered at noon.\n\n\
             {NO_FILE}\n\n\
             - article.md\n\n\
             thread-name: Lantern"
        )
    );
    // #12832 crit 9: with one real save the claim stays as written, and the
    // teaser no file covers is flagged.
    let calls = [saved("article.md", "/p/article.md")];
    let out = settle_files("I saved the article and the teaser.", &calls);
    assert!(
        out.starts_with("I saved the article and the teaser."),
        "{out}"
    );
    assert!(!out.contains(NO_FILE), "{out}");
    assert!(out.contains("Not saved: the teaser."), "{out}");
}

/// Why: #12832 criterion 9 — one file saved, the reply claims an article and
/// a teaser; the teaser no saved file covers is flagged as not saved.
#[test]
fn an_unnamed_artifact_claim_beside_one_save_is_flagged() {
    let calls = [saved("article.md", "/p/article.md")];
    let out = settle_files("I saved the article and the teaser.", &calls);
    assert!(
        out.contains("Not saved: the teaser. No such file was written this turn."),
        "{out}"
    );
    assert!(!out.contains("the article."), "{out}");
}

/// Why: #12832 criterion 9 — the teaser's own save failed; the claim of it is
/// flagged the same way.
#[test]
fn an_unnamed_artifact_claim_beside_a_failed_save_is_flagged() {
    let mut failed = saved("teaser.md", "/p/teaser.md");
    failed.ok = false;
    let calls = [saved("article.md", "/p/article.md"), failed];
    let out = settle_files("I saved the article and the teaser.", &calls);
    assert!(
        out.contains("Not saved: the teaser. No such file was written this turn."),
        "{out}"
    );
}

/// Why: #12832 criterion 9 — a claim of only the saved artifact is left as
/// written; the reply only gains the saved-files note.
#[test]
fn a_claim_of_only_the_saved_artifact_is_unchanged() {
    let calls = [saved("article.md", "/p/article.md")];
    let out = settle_files("I saved the article.", &calls);
    assert_eq!(
        out,
        format!("I saved the article.\n\n{SAVED_FILES_HEAD} `article.md` at `/p/article.md`.")
    );
}

/// Why: #12832 (Dc4 UAT at 553b75d7e3) — one long save ran out the ask's
/// time. The prompt and the tool description steer to two short saves, and
/// to a save before any claim.
#[test]
fn the_prompt_and_tool_steer_to_two_short_saves() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let steer = "Save an article and its teaser as two separate `save_markdown` calls, each short.";
    let before = "Call `save_markdown` before you say any file was saved";
    let prompt = system_prompt(&home, "x");
    let tool = SaveMarkdownTool::new(&home, "thr_00000000000000aa").schema();
    let description = tool["function"]["description"].as_str().unwrap_or_default();
    for text in [prompt.as_str(), description] {
        assert!(text.contains(steer), "{text}");
        assert!(text.contains(before), "{text}");
    }
}

/// Why: #12832 — at most `MAX_ATTACHMENTS_PER_TURN` saves per ask; the next
/// one is refused with a clear message and writes nothing.
#[tokio::test]
async fn a_ninth_save_in_one_ask_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let tool = SaveMarkdownTool::new(&home, "thr_00000000000000bb");
    for n in 0..MAX_ATTACHMENTS_PER_TURN {
        let result = tool
            .execute(json!({ "content": "# x\n", "title": format!("part {n}") }))
            .await;
        assert!(!result.is_error(), "{n}: {}", result.content());
    }
    let result = tool
        .execute(json!({ "content": "# x\n", "title": "one too many" }))
        .await;
    assert!(result.is_error(), "{}", result.content());
    assert!(
        result.content().contains("at most 8 files per ask"),
        "{}",
        result.content()
    );
    let listed = AttachmentStore::for_home(&home)
        .list("thr_00000000000000bb")
        .unwrap();
    assert_eq!(listed.len(), MAX_ATTACHMENTS_PER_TURN);
}

/// Why: #12832 — the instructions say when to use the tool, briefly.
#[test]
fn the_system_prompt_says_when_to_save_markdown() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let prompt = system_prompt(&home, "x");
    assert!(
        prompt.contains(&format!(
            "`{SAVE_MARKDOWN_TOOL_NAME}`: when the user asks you to write"
        )),
        "{prompt}"
    );
    assert!(prompt.contains("never a filesystem path"), "{prompt}");
    // #12832 criterion 7: export by `source`, never retype.
    assert!(
        prompt.contains("pass its title or OKG path as `source`"),
        "{prompt}"
    );
    assert!(
        prompt.contains("Never retype or paraphrase a document into `content`"),
        "{prompt}"
    );
}

/// The author's current text, in the doc store, after an editor save.
const CURRENT: &str = "# The Blue Shelf\n\nSeven shelves, and the author's saved edit. \
                       [Notebook](https://example.invalid/notebook)\n";

/// The provenance header a `source` export of `CURRENT` starts with.
const HEADER: &str = "> Exported unchanged from OKG `sources/draft.md`. \
                      Notebook: <https://example.invalid/notebook>\n\n";

/// An OKG whose ingested copy of `draft.md` is stale beside the doc store's
/// current file, as in the Dc4 UAT (the mirror was not re-ingested).
fn stale_okg(home: &crate::assistants::AssistantHome, root: &std::path::Path) {
    let okg = home.okg_dir();
    let store = root.join("store");
    std::fs::create_dir_all(okg.join("sources")).unwrap();
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(store.join("draft.md"), CURRENT).unwrap();
    registry(&okg, &store);
    std::fs::write(
        okg.join("sources/draft.md"),
        "---\ntitle: draft\nsource_id: desk\nsource_path: draft.md\n---\n\n\
         # The Blue Shelf\n\nSeven rings, before the edit.\n",
    )
    .unwrap();
}

/// Why: #12832 criterion 7 (Dc4 UAT) — an export held invented text because
/// the model retyped a stale OKG copy. With `source`, by title or OKG path,
/// the stored bytes are the doc store's current file, unchanged, after a
/// header naming its OKG path and Notebook link (crit 7, UAT at 6c575d4cf9).
#[tokio::test]
async fn a_source_export_copies_the_doc_store_file_not_the_stale_okg_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    stale_okg(&home, tmp.path());
    let session = "thr_00000000000000cc";
    let tool = SaveMarkdownTool::new(&home, session);
    for source in ["the blue shelf", "sources/draft.md"] {
        let result = tool.execute(json!({ "source": source })).await;
        assert!(!result.is_error(), "{source}: {}", result.content());
        let body: Value = serde_json::from_str(result.content()).unwrap();
        let stored = std::fs::read_to_string(body["path"].as_str().unwrap()).unwrap();
        assert_eq!(stored, format!("{HEADER}{CURRENT}"), "{source}");
    }
    let listed = AttachmentStore::for_home(&home).list(session).unwrap();
    assert_eq!(listed.len(), 2);
    // The file name comes from the document's title when none is given.
    assert!(listed[0].stored_path.ends_with("the-blue-shelf.md"));
}

/// Why: #12832 crit 7 (owner UAT at 6c575d4cf9) — on the natural prompt the
/// model searched the OKG, then saved invented `content` for the document it
/// found. A `content` save whose heading or title is a document's title, or
/// names a document this ask read, is refused with the `source` to pass; the
/// `source` export then keeps the exact bytes behind its provenance header.
#[tokio::test]
async fn inline_content_for_a_known_document_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    stale_okg(&home, tmp.path());
    let retyped = "# The Blue Shelf\n\nSeven rings, retyped and invented.\n";
    let teaser = "A shelf, a letter, and a summer that would not end.\n";
    let llm = Arc::new(Scripted::new(vec![
        tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": "blue shelf" })),
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "content": retyped, "title": "Blue Shelf article" }),
        ),
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "content": teaser, "title": "The Blue Shelf: teaser" }),
        ),
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "source": "The Blue Shelf", "title": "Blue Shelf article" }),
        ),
        text("Saved the article."),
    ]));
    AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(Some(AskOrigin::Cli))
        .ask("Save the current author-edited The Blue Shelf as an article and a teaser.")
        .await
        .unwrap();

    let last = format!("{:?}", llm.requests().last().unwrap());
    let refusal = "existing document: pass source=\\\"The Blue Shelf\\\"";
    assert_eq!(last.matches(refusal).count(), 2, "{last}");
    let listed = AttachmentStore::for_home(&home)
        .list(&ask_thread_id(home.id()))
        .unwrap();
    assert_eq!(listed.len(), 1, "{listed:?}");
    let stored = std::fs::read_to_string(&listed[0].stored_path).unwrap();
    assert_eq!(stored, format!("{HEADER}{CURRENT}"));

    // The teaser was refused for naming the document this ask read; with no
    // such read it is new writing, saved and labelled.
    let okg = home.okg_dir();
    // #13620: the documents a search returning every OKG file would give.
    let (docs, _) = documents_of(&okg, &seam::okg_files(&okg));
    let title = Some("The Blue Shelf: teaser");
    assert_eq!(retyped_document(&docs, title, teaser, &[]), None);
    let read = ToolCallRecord {
        name: OKG_SEARCH_TOOL_NAME.into(),
        server: BUILTIN_SERVER.into(),
        ok: true,
        text: "sources/draft.md:6: # The Blue Shelf".into(),
    };
    let named = retyped_document(&docs, title, teaser, std::slice::from_ref(&read));
    assert_eq!(named.as_deref(), Some("The Blue Shelf"));
    // Case, spacing and punctuation do not hide a title; another title is new text.
    for (title, body, want) in [
        (
            Some("  the BLUE   shelf! "),
            "plain text\n",
            Some("The Blue Shelf"),
        ),
        (None, "## The blue-shelf\n\nx\n", Some("The Blue Shelf")),
        (Some("Shelf notes"), "# Notes\n", None),
    ] {
        let got = retyped_document(&docs, title, body, std::slice::from_ref(&read));
        assert_eq!(got.as_deref(), want, "{title:?} {body:?}");
    }
}

/// Why: #12832 criterion 7 and Dc4 — exactly one of `content` or `source`;
/// a `source` is a title or OKG path, never a filesystem path, so the model
/// still cannot choose a file.
#[tokio::test]
async fn content_and_source_are_one_or_the_other() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    stale_okg(&home, tmp.path());
    let tool = SaveMarkdownTool::new(&home, "thr_00000000000000dd");
    let outside = tmp.path().join("store/draft.md");
    for (args, says) in [
        (
            json!({ "content": "# x\n", "source": "The Blue Shelf" }),
            "not both",
        ),
        (json!({ "title": "x" }), "give `content`"),
        (
            json!({ "source": outside.display().to_string() }),
            "no document",
        ),
        (json!({ "source": "/etc/hosts" }), "no document"),
        (
            json!({ "source": "The Blue Shelf!" }),
            "closest titles: The Blue Shelf",
        ),
        (json!({ "source": 7 }), "must be text"),
    ] {
        let result = tool.execute(args.clone()).await;
        assert!(result.is_error(), "{args}: {}", result.content());
        assert!(
            result.content().contains(says),
            "{args}: {}",
            result.content()
        );
    }
    assert!(!home.attachments_dir().join("thr_00000000000000dd").exists());
}

/// Why: #12832 Dc4 — a files session is a UI thread id or refused, never
/// replaced by another store.
#[test]
fn a_files_session_is_a_ui_thread_id_or_refused() {
    let ok = FilesSession::parse("thr_0123456789abcdef").unwrap();
    assert_eq!(ok.as_str(), "thr_0123456789abcdef");
    for bad in [
        "",
        "thr_",
        "thr_0123456789ABCDEF",
        "thr_0123456789abcde",
        "thr_0123456789abcdef0",
        "ta-ask:uat",
        "../thr_0123456789abcdef",
        "thr_0123456789abcdeg",
    ] {
        assert!(FilesSession::parse(bad).is_err(), "{bad}");
        assert!(
            serde_json::from_value::<FilesSession>(json!(bad)).is_err(),
            "{bad}"
        );
    }
    assert_eq!(
        serde_json::to_value(&ok).unwrap(),
        json!("thr_0123456789abcdef")
    );
}

/// Why: #12832 D1 — after a `save_markdown` call that saved nothing, the
/// reply carries one notice, and it never says the assistant has no save
/// tool; a turn that never called `save_markdown` keeps the #12841 check.
#[test]
fn a_failed_save_shows_one_notice_that_never_denies_the_tool() {
    use crate::ask::artifact_claims::{CANNOT_SAVE, checked};
    use crate::ask::turn_settle::settle_saves;
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let answer = "I saved the draft to draft.md.\n\nI created the review canvas.";
    let mut failed = saved("draft.md", "/p/draft.md");
    failed.ok = false;
    let out = settle_saves(answer, &home, &[failed]);
    assert_eq!(out.matches(NO_FILE).count(), 1, "{out}");
    assert!(!out.contains(CANNOT_SAVE), "{out}");
    assert!(!out.contains("I created"), "{out}");
    // Not called: exactly the #12841 check, with its own notice.
    let out = settle_saves(answer, &home, &[]);
    assert_eq!(out, checked(answer, &home, &[]));
    assert!(out.contains(CANNOT_SAVE), "{out}");
    assert!(!out.contains(NO_FILE), "{out}");
}

/// `answer` settled as a turn that saved `article.md` and nothing else.
fn settled_beside_the_article(answer: &str) -> String {
    use crate::ask::turn_settle::settle_saves;
    let tmp = tempfile::tempdir().unwrap();
    let calls = [saved("article.md", "/p/article.md")];
    settle_saves(answer, &instance(&tmp), &calls)
}

/// Assert `out` keeps `kept`, says once that `noun` was not saved, never
/// denies the tool, and lists the saved article.
fn assert_flags_once(out: &str, kept: &str, noun: &str) {
    use crate::ask::artifact_claims::CANNOT_SAVE;
    assert!(out.starts_with(kept), "{out}");
    let note = format!("Not saved: the {noun}. No such file was written this turn.");
    assert_eq!(out.matches(&note).count(), 1, "{out}");
    assert_eq!(out.matches("Not saved").count(), 1, "{out}");
    assert!(!out.contains(CANNOT_SAVE), "{out}");
    assert!(!out.contains(NO_FILE), "{out}");
    assert!(
        out.ends_with(&format!(
            "{SAVED_FILES_HEAD} `article.md` at `/p/article.md`."
        )),
        "{out}"
    );
}

/// Why: #12832 review — one save switched off the unbacked-claim check, so a
/// report no file holds stood beside the saved article.
#[test]
fn a_report_claimed_beside_one_save_is_flagged() {
    let answer = "I saved the article and the report.";
    let out = settled_beside_the_article(answer);
    assert_flags_once(&out, answer, "report");
}

/// Why: #12832 review — "created" claims are checked on a turn that saved a
/// file, as on a turn with no write.
#[test]
fn a_canvas_created_beside_one_save_is_flagged() {
    let answer = "I saved the article. I also created the review canvas.";
    let out = settled_beside_the_article(answer);
    assert_flags_once(&out, answer, "canvas");
}

/// Why: #12832 review — a claim every saved file backs gets no not-saved
/// note, by the old nouns or by the claim nouns now checked after a save.
#[test]
fn claims_of_saved_artifacts_by_main_nouns_are_not_flagged() {
    use crate::ask::turn_settle::settle_saves;
    for answer in [
        "I saved the article.",
        "I saved the article as a file.",
        "I saved the outline of the Q3 plan.",
    ] {
        let out = settled_beside_the_article(answer);
        assert_eq!(
            out,
            format!("{answer}\n\n{SAVED_FILES_HEAD} `article.md` at `/p/article.md`."),
        );
    }
    let tmp = tempfile::tempdir().unwrap();
    let calls = [
        saved("article.md", "/p/article.md"),
        saved("q3-report.md", "/p/q3-report.md"),
    ];
    let answer = "I saved the article. I also created the report.";
    let out = settle_saves(answer, &instance(&tmp), &calls);
    assert_eq!(
        out,
        format!(
            "{answer}\n\n{SAVED_FILES_HEAD} `article.md` at `/p/article.md`; \
             `q3-report.md` at `/p/q3-report.md`."
        )
    );
}

/// Why: #12832 delta review — a draft, document, doc or file claimed beside
/// the saved article was never flagged, so the reply named a file not written.
#[test]
fn a_draft_or_document_claimed_beside_one_save_is_flagged() {
    for (answer, noun) in [
        ("I saved the article and the draft.", "draft"),
        ("I saved the article and a document.", "document"),
        ("I saved the article and the doc.", "doc"),
        ("I saved the article and the file.", "file"),
    ] {
        let out = settled_beside_the_article(answer);
        assert_flags_once(&out, answer, noun);
    }
    // A generic noun that only re-describes the saved file is no claim.
    for answer in [
        "I saved the draft.",
        "I saved it as a document.",
        "I saved the article as a draft.",
    ] {
        let out = settled_beside_the_article(answer);
        assert_eq!(
            out,
            format!("{answer}\n\n{SAVED_FILES_HEAD} `article.md` at `/p/article.md`."),
        );
    }
}

/// Why: #12832 delta review — generic claims are counted: two with one saved
/// file leave one unbacked; two saved files back both.
#[test]
fn generic_claims_are_counted_against_the_saved_files() {
    use crate::ask::turn_settle::settle_saves;
    let answer = "I saved the draft and the document.";
    let out = settled_beside_the_article(answer);
    assert_flags_once(&out, answer, "document");
    let tmp = tempfile::tempdir().unwrap();
    let calls = [
        saved("article.md", "/p/article.md"),
        saved("teaser.md", "/p/teaser.md"),
    ];
    let out = settle_saves(answer, &instance(&tmp), &calls);
    assert_eq!(
        out,
        format!(
            "{answer}\n\n{SAVED_FILES_HEAD} `article.md` at `/p/article.md`; \
             `teaser.md` at `/p/teaser.md`."
        )
    );
}
