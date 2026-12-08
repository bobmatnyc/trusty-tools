//! Unit tests for `ask::writing_flow` (#12832 criterion 10).
//!
//! Test: this module IS the test surface.

use serde_json::json;

use super::instance;
use crate::ask::SAVE_MARKDOWN_TOOL_NAME;
use crate::ask::live_state::{BUILTIN_SERVER, ToolCallRecord};
use crate::ask::writing_flow::{INCOMPLETE, asks_for_both, missing, settled};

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

/// Why: #12832 criterion 10 under the ruled reading — only saves in this
/// ask's own thread store count. A teaser saved in another thread, one that
/// is recorded but not on disk, one in a sub-folder, and a failed call each
/// leave the teaser missing; both in this thread complete the flow.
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
    let want = format!("Done.\n\n{INCOMPLETE} the teaser was not saved in this thread.");
    for teaser in [elsewhere, not_on_disk, nested, failed] {
        let calls = [article.clone(), teaser.clone()];
        let out = settled("Done.", QUESTION, &calls, &home, SESSION);
        assert_eq!(out, want, "{teaser:?}");
    }
    let calls = [article, teaser_here];
    assert_eq!(settled("Done.", QUESTION, &calls, &home, SESSION), "Done.");
    // The same two files judged for another thread are not in it.
    let out = settled("Done.", QUESTION, &calls, &home, OTHER);
    assert!(
        out.contains("the article and the teaser were not saved"),
        "{out}"
    );
}

/// Why: #12832 criterion 10 applies to a request for an article and a
/// teaser only; any other answer is returned byte for byte. The note goes
/// before a closing `thread-name:` line.
#[test]
fn a_question_not_asking_for_both_is_unchanged() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    for question in [
        "write a teaser",
        "What is the teaser of this article?",
        "draft the article",
    ] {
        assert!(!asks_for_both(question), "{question}");
        let answer = "I handed it off.\n\nthread-name: Shelf";
        assert_eq!(settled(answer, question, &[], &home, SESSION), answer);
    }
    assert!(asks_for_both(
        "Save the current author-edited The Blue Shelf as an article and a teaser."
    ));
    let out = settled(
        "Proposed.\n\nthread-name: Shelf",
        QUESTION,
        &[],
        &home,
        SESSION,
    );
    assert_eq!(
        out,
        format!(
            "Proposed.\n\n{INCOMPLETE} the article and the teaser were not saved in this \
             thread.\n\nthread-name: Shelf"
        )
    );
}

/// Why: a file covers the artifact its name holds (`teaser` before
/// `article`), one artifact per file; a file naming neither covers the first
/// artifact still open.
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
    ];
    for (files, want) in cases {
        let files: Vec<String> = files.iter().map(|f| f.to_string()).collect();
        assert_eq!(missing(&files), want, "{files:?}");
    }
}
