//! Unit tests for `ask::writing_flow` (#12832 criterion 10).
//!
//! Test: this module IS the test surface.

use serde_json::json;

use super::instance;
use crate::ask::SAVE_MARKDOWN_TOOL_NAME;
use crate::ask::live_state::{BUILTIN_SERVER, ToolCallRecord};
use crate::ask::writing_flow::{INCOMPLETE, artifact_of, asks_for_both, missing, settled};
use crate::attachments::AttachmentStore;

const SESSION: &str = "thr_00000000000000aa";
const OTHER: &str = "thr_00000000000000bb";
const QUESTION: &str = "Write the article and a teaser.";

/// A successful `save_markdown` record for `path`.
fn saved(path: &std::path::Path) -> ToolCallRecord {
    let file = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    ToolCallRecord {
        name: SAVE_MARKDOWN_TOOL_NAME.into(),
        server: BUILTIN_SERVER.into(),
        ok: true,
        text: json!({ "status": "saved", "file": file, "path": path.display().to_string(), "bytes": 3 })
            .to_string(),
    }
}

/// Write `file` with a body under `dir`, creating `dir`; its path.
fn written(dir: &std::path::Path, file: &str) -> std::path::PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join(file);
    std::fs::write(&path, "x\n").unwrap();
    path
}

/// Why: #12832 criterion 10 — only this turn's saves into the ask's own
/// store count. A teaser saved in another store, one that is recorded
/// but not on disk, one in a sub-folder, and a failed call each leave the
/// teaser missing; both saved here complete the flow.
#[test]
fn a_save_outside_this_threads_store_does_not_count() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let here = home.attachments_dir().join(SESSION);
    let article = saved(&written(&here, "article.md"));
    let teaser_here = saved(&written(&here, "teaser.md"));
    let elsewhere = saved(&written(&home.attachments_dir().join(OTHER), "teaser.md"));
    let not_on_disk = saved(&here.join("teaser-2.md"));
    let nested = saved(&written(&here.join("sub"), "teaser.md"));
    let mut failed = teaser_here.clone();
    failed.ok = false;
    let want = format!("Done.\n\n{INCOMPLETE} the teaser was not saved for this request.");
    for teaser in [elsewhere, not_on_disk, nested, failed] {
        let calls = [article.clone(), teaser.clone()];
        let out = settled("Done.", QUESTION, &calls, &home, SESSION);
        assert_eq!(out, want, "{teaser:?}");
    }
    let calls = [article, teaser_here];
    assert_eq!(settled("Done.", QUESTION, &calls, &home, SESSION), "Done.");
    // The same two saves judged for another store are not in it.
    let out = settled("Done.", QUESTION, &calls, &home, OTHER);
    assert!(
        out.contains("the article and the teaser were not saved for this request"),
        "{out}"
    );
}

/// Why: #12832 criterion 10, review G1 input 1 — a user upload lands in the
/// same store and manifest as the assistant's saves, yet it is never an
/// artifact of this request: the uploaded article does not cover the article
/// when the turn saves only the teaser, nor anything when it saves nothing.
#[test]
fn a_user_upload_never_covers_an_artifact() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let here = home.attachments_dir().join(SESSION);
    AttachmentStore::for_home(&home)
        .store(
            SESSION,
            "the-blue-shelf.md",
            Some("text/markdown"),
            b"# The Blue Shelf\n",
        )
        .unwrap();
    let teaser = saved(&written(&here, "the-blue-shelf-teaser.md"));
    let want = format!("Done.\n\n{INCOMPLETE} the article was not saved for this request.");
    assert_eq!(settled("Done.", QUESTION, &[teaser], &home, SESSION), want);
    let want = format!(
        "Done.\n\n{INCOMPLETE} the article and the teaser were not saved for this request."
    );
    assert_eq!(settled("Done.", QUESTION, &[], &home, SESSION), want);
}

/// Why: #12832 criterion 10, review G1 inputs 2 and 3 — files an earlier
/// request saved in the same thread store never cover this request: a turn
/// that saves nothing names both artifacts, a turn that saves only the
/// teaser names the article, and a revision of an earlier article covers
/// the article only, never the teaser.
#[test]
fn an_earlier_requests_files_never_cover_this_request() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let here = home.attachments_dir().join(SESSION);
    let files = AttachmentStore::for_home(&home);
    for title in [
        "meeting notes",
        "agenda",
        "Blue Shelf article",
        "blue shelf",
    ] {
        files.save_markdown(SESSION, Some(title), "x\n").unwrap();
    }
    let both = format!(
        "Done.\n\n{INCOMPLETE} the article and the teaser were not saved for this request."
    );
    assert_eq!(settled("Done.", QUESTION, &[], &home, SESSION), both);
    let teaser = saved(&written(&here, "teaser.md"));
    let article = format!("Done.\n\n{INCOMPLETE} the article was not saved for this request.");
    assert_eq!(
        settled("Done.", QUESTION, &[teaser], &home, SESSION),
        article
    );
    let revised = saved(&written(&here, "blue-shelf-revised.md"));
    let out = settled("Done.", QUESTION, &[revised], &home, SESSION);
    assert_eq!(
        out,
        format!("Done.\n\n{INCOMPLETE} the teaser was not saved for this request.")
    );
}

/// Why: #12832 criterion 10, review B2 — every request for an article and a
/// teaser runs the check, whatever verb asks for it.
#[test]
fn each_request_for_both_runs_the_check() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    for question in [
        "I need an article and a teaser for The Blue Shelf",
        "Rewrite The Blue Shelf as an article and a teaser",
        "Can you start writing the article and the teaser?",
        "Turn it into an article plus a teaser",
        "Give me an article and a teaser",
        "write the Blue Shelf article and a teaser, and save them",
        "Save the current author-edited The Blue Shelf as an article and a teaser.",
    ] {
        assert!(asks_for_both(question), "{question}");
        let out = settled("Handed off.", question, &[], &home, SESSION);
        assert!(out.contains(INCOMPLETE), "{question}: {out}");
    }
}

/// Why: #12832 criterion 10 applies to a request for an article and a
/// teaser only; any other answer is returned byte for byte. The note goes
/// before a closing `thread-name:` line.
#[test]
fn a_question_not_asking_for_both_is_unchanged() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let here = SESSION;
    for question in [
        "write a teaser",
        "What is the teaser of this article?",
        "draft the article",
    ] {
        assert!(!asks_for_both(question), "{question}");
        let answer = "I handed it off.\n\nthread-name: Shelf";
        assert_eq!(settled(answer, question, &[], &home, here), answer);
    }
    let out = settled(
        "Proposed.\n\nthread-name: Shelf",
        QUESTION,
        &[],
        &home,
        here,
    );
    assert_eq!(
        out,
        format!(
            "Proposed.\n\n{INCOMPLETE} the article and the teaser were not saved for this \
             request.\n\nthread-name: Shelf"
        )
    );
}

/// Why: a file covers the artifact its name holds as a whole word (`teaser`
/// before `article`, review N2); the same title saved twice is one artifact
/// (review N1); a file naming neither covers the first artifact still open.
#[test]
fn files_cover_the_article_and_teaser_by_name_or_in_order() {
    let cases: Vec<(Vec<&str>, Vec<&str>)> = vec![
        (vec![], vec!["article", "teaser"]),
        (vec!["teaser.md"], vec!["article"]),
        (vec!["blue-shelf.md"], vec!["teaser"]),
        (vec!["blue-shelf.md", "teaser.md"], vec![]),
        (vec!["blue-shelf.md", "blue-shelf-short.md"], vec![]),
        (vec!["article.md", "teaser.md"], vec![]),
        (vec!["article.md", "article-2.md"], vec!["teaser"]),
        (vec!["article-teaser.md"], vec!["article"]),
        // N1: one title saved twice gets the store's `.<8 hex>` suffix.
        (
            vec!["the-blue-shelf.md", "the-blue-shelf.1a2b3c4d.md"],
            vec!["teaser"],
        ),
        // N2: `subteaser` is no teaser, so it covers the article in order.
        (vec!["subteaser.md"], vec!["teaser"]),
    ];
    for (files, want) in cases {
        let files: Vec<String> = files.iter().map(|f| f.to_string()).collect();
        assert_eq!(missing(&files), want, "{files:?}");
    }
    for (file, want) in [
        ("particle-physics.md", None),
        ("subteaser.md", None),
        ("blue-shelf-article.md", Some("article")),
        ("blue-shelf-teasers.md", Some("teaser")),
        ("blue-shelf-teaser.1a2b3c4d.md", Some("teaser")),
    ] {
        assert_eq!(artifact_of(file), want, "{file}");
    }
}
