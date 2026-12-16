//! #12795: a file the owner approved into `media/<kind>/<doc-id>.md` is
//! readable in a later turn, by path or by doc id, and a reply citing it
//! keeps the path.
//!
//! Turn 1 is the real gated save (`approved_save_tests::approved`); turn 2
//! is a fresh engine ask. Both run as the owner (`cli`) origin.
//! Test: this module IS the test surface.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;
use trusty_code::tools::ToolExecutor;

use super::approved_save_tests::{BRIEF, approved, brief_args, brief_id, project_home};
use super::{Scripted, empty_servers, text, tool_call};
use crate::ask::cited_sources::{checked, conversation_note};
use crate::ask::read_saved::{READ_SAVED_MARKDOWN_TOOL_NAME, ReadSavedMarkdownTool};
use crate::ask::{AskEngine, AskOrigin};
use crate::assistants::AssistantHome;

/// The one line of `BRIEF` a read-back must carry.
const BRIEF_LINE: &str = "Revenue grew 12%.";

/// `media/briefs/<brief_id>.md`, the path the save approved.
fn named() -> String {
    format!("media/briefs/{}.md", brief_id())
}

/// Turn 2: the model reads `name` back, then replies `reply`. Returns the
/// tool results the second model request held, and the answer.
async fn read_back(
    tmp: &tempfile::TempDir,
    home: &AssistantHome,
    name: &str,
    reply: &str,
) -> (Vec<String>, String) {
    let llm = Arc::new(Scripted::new(vec![
        tool_call(READ_SAVED_MARKDOWN_TOOL_NAME, json!({ "name": name })),
        text(reply),
    ]));
    let answer = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(tmp))
        .with_origin(Some(AskOrigin::Cli))
        .ask("read back the saved brief and quote it")
        .await
        .unwrap();
    let tools = llm.requests()[1]
        .messages
        .iter()
        .filter(|m| m.role == "tool")
        .filter_map(|m| m.content.clone())
        .collect();
    (tools, answer)
}

/// Why: #12795 — after an approved save, a later turn asked for the file by
/// its path and the read tool could not open `media/`; the reply then said
/// the file was never saved. Fails before the fix: the tool refused a path,
/// and the failed read left the cited path with a "no file … exists" note.
#[tokio::test]
async fn a_saved_media_file_is_read_back_by_path_in_a_later_turn() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, _project) = project_home(&tmp);
    approved(&home, brief_args()).await;
    let reply = format!("The brief at `{}` says: {BRIEF_LINE}", named());

    let (tools, answer) = read_back(&tmp, &home, &named(), &reply).await;

    assert!(tools.iter().any(|t| t.contains(BRIEF_LINE)), "{tools:?}");
    assert!(!answer.contains(&conversation_note(&named())), "{answer}");
    assert!(answer.contains(&format!("`{}`", named())), "{answer}");
}

/// Why: #12795 — the save reply names the doc id, so the model may ask for
/// the file by that id alone. Fails before the fix: the id is no name in the
/// conversation's store, so the tool only listed the store.
#[tokio::test]
async fn a_saved_media_file_is_read_back_by_doc_id_in_a_later_turn() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, _project) = project_home(&tmp);
    approved(&home, brief_args()).await;

    let (tools, _answer) = read_back(&tmp, &home, &brief_id(), BRIEF_LINE).await;

    assert!(tools.iter().any(|t| t.contains(BRIEF_LINE)), "{tools:?}");
    assert!(BRIEF.contains(BRIEF_LINE));
}

/// Why: #12795 — a reply that cites a `media/` path saved in an earlier turn
/// keeps it, since the file is on disk. Fails before the fix: only a save
/// made this turn was evidence.
#[tokio::test]
async fn a_media_path_saved_in_an_earlier_turn_is_a_resolved_citation() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, _project) = project_home(&tmp);
    approved(&home, brief_args()).await;
    let reply = format!("It is saved at `{}`.", named());

    let out = checked(&reply, &home, "where is the brief?", &[]);

    assert_eq!(out.as_ref(), reply.as_str());
}

/// Text of a file outside the project that no read may return.
const OUTSIDE_LINE: &str = "OUTSIDE-THE-PROJECT";

/// `<project>/media/briefs/<brief_id>.md` holding `BRIEF`, written directly:
/// the read reads only the disk.
fn plant_brief(project: &Path) -> PathBuf {
    let dir = project.join("media").join("briefs");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{}.md", brief_id()));
    std::fs::write(&path, BRIEF).unwrap();
    path
}

/// `<tmp>/outside` with `briefs/<brief_id>.md` and `<brief_id>.md`, both
/// holding [`OUTSIDE_LINE`].
fn plant_outside(tmp: &tempfile::TempDir) -> PathBuf {
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(outside.join("briefs")).unwrap();
    let file = format!("{}.md", brief_id());
    std::fs::write(outside.join("briefs").join(&file), OUTSIDE_LINE).unwrap();
    std::fs::write(outside.join(&file), OUTSIDE_LINE).unwrap();
    outside
}

/// Why: #12795 — the read takes a kind and a doc id only: a traversal, an
/// absolute path, a symlinked `media` or kind directory, a symlink or FIFO
/// at the file, an unknown or malformed kind, a malformed id and a missing
/// file are each refused, none returns a byte of any file, and no refusal
/// names a path beyond the relative one.
#[tokio::test]
async fn every_unsafe_media_read_is_refused_before_any_read() {
    type Setup = fn(&tempfile::TempDir, &Path) -> String;
    let id = brief_id();
    let cases: [(&str, Setup); 13] = [
        ("traversal inside media", |_, p| {
            plant_brief(p);
            format!("media/briefs/../briefs/{}.md", brief_id())
        }),
        ("traversal above media", |_, p| {
            plant_brief(p);
            format!("../media/briefs/{}.md", brief_id())
        }),
        ("kind is ..", |_, p| {
            plant_brief(p);
            format!("media/../{}.md", brief_id())
        }),
        ("absolute path", |_, p| plant_brief(p).display().to_string()),
        ("symlinked media", |t, p| {
            std::os::unix::fs::symlink(plant_outside(t), p.join("media")).unwrap();
            named()
        }),
        ("symlinked kind", |t, p| {
            std::fs::create_dir_all(p.join("media")).unwrap();
            let target = plant_outside(t).join("briefs");
            std::os::unix::fs::symlink(target, p.join("media").join("briefs")).unwrap();
            named()
        }),
        ("symlink file", |t, p| {
            let path = plant_brief(p);
            std::fs::remove_file(&path).unwrap();
            let target = plant_outside(t).join(format!("{}.md", brief_id()));
            std::os::unix::fs::symlink(target, &path).unwrap();
            named()
        }),
        ("fifo", |_, p| {
            let path = plant_brief(p);
            std::fs::remove_file(&path).unwrap();
            let made = std::process::Command::new("mkfifo")
                .arg(&path)
                .status()
                .unwrap();
            assert!(made.success());
            named()
        }),
        ("unknown kind", |_, p| {
            plant_brief(p);
            format!("media/memos/{}.md", brief_id())
        }),
        ("upper-case kind", |_, p| {
            plant_brief(p);
            format!("media/Briefs/{}.md", brief_id())
        }),
        ("id with no hash", |_, p| {
            plant_brief(p);
            "media/briefs/q4-brief.md".to_string()
        }),
        ("upper-case id", |_, p| {
            plant_brief(p);
            format!("media/briefs/{}.md", brief_id().to_uppercase())
        }),
        ("missing file", |_, p| {
            plant_brief(p);
            "media/briefs/q4-brief-00000000.md".to_string()
        }),
    ];
    for (label, setup) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let (home, project) = project_home(&tmp);
        let name = setup(&tmp, &project);
        let tool = ReadSavedMarkdownTool::new(&home, "thr_00000000000012e6");
        let result = tool.execute(json!({ "name": name })).await;
        let text = result.content();
        assert!(result.is_error(), "{label}: {text}");
        assert!(!text.contains(BRIEF_LINE), "{label}: {text}");
        assert!(!text.contains(OUTSIDE_LINE), "{label}: {text}");
        let tmp_path = tmp.path().canonicalize().unwrap();
        assert!(
            !text.contains(&tmp_path.display().to_string()),
            "{label}: {text}"
        );
        assert!(
            !text.contains(&project.display().to_string()),
            "{label}: {text}"
        );
    }
    // The missing file is a plain not-found naming the relative path only.
    let tmp = tempfile::tempdir().unwrap();
    let (home, project) = project_home(&tmp);
    plant_brief(&project);
    let missing = "media/briefs/q4-brief-00000000.md";
    let tool = ReadSavedMarkdownTool::new(&home, "thr_00000000000012e6");
    let result = tool.execute(json!({ "name": missing })).await;
    assert!(
        result
            .content()
            .contains(&format!("no saved file `{missing}`")),
        "{}",
        result.content()
    );
    // The planted file itself reads, so each refusal above is the case's own.
    let ok = tool.execute(json!({ "name": named() })).await;
    assert!(!ok.is_error(), "{}", ok.content());
    assert!(ok.content().contains(BRIEF_LINE), "{}", ok.content());
    assert!(ok.content().contains(&format!("`media/briefs/{id}.md`")));
}

/// Why: #12795 — a cited `media/` path with no file on disk still gets the
/// note; only a file that exists resolves.
#[test]
fn a_media_path_with_no_file_on_disk_still_gets_the_note() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, project) = project_home(&tmp);
    plant_brief(&project);
    let other = "media/briefs/q4-brief-00000000.md";
    let reply = format!("It is saved at `{other}`.");

    let out = checked(&reply, &home, "where is the brief?", &[]);

    assert_eq!(out, format!("It is saved at {}.", conversation_note(other)));
}
