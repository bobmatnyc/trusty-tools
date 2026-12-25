//! The file notes of earlier turns, apart from the turn log (#14330).
//!
//! Test: this module IS the test surface.

use std::path::PathBuf;
use std::sync::Arc;

use serde::Deserialize;

use super::attachments_input_tests::{SESSION, png, upload};
use super::{Scripted, empty_servers, instance, text};
use crate::ask::attachments_notes::{TURN_FILES_LOG, fill};
use crate::ask::{AskEngine, AskOrigin, FilesSession, TurnLog};
use crate::assistants::AssistantHome;

/// The turn record as `ta` had it before #14330, field for field.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)] // Parsed for its strictness; two fields are read.
struct RecordBefore {
    v: u32,
    at: String,
    #[serde(default)]
    asked_at: Option<String>,
    question: String,
    answer: String,
    #[serde(default)]
    thread_key: Option<String>,
    #[serde(default)]
    turn_id: Option<String>,
    #[serde(default)]
    origin: Option<AskOrigin>,
}

/// One ask of `question`, with a text file and an image when `files`; the
/// first user message the model was sent.
async fn turn(
    tmp: &tempfile::TempDir,
    home: &AssistantHome,
    question: &str,
    files: bool,
) -> String {
    let names = if files {
        vec![
            upload(home, "notes.txt", b"three"),
            upload(home, "shot.png", &png()),
        ]
    } else {
        Vec::new()
    };
    let llm = Arc::new(Scripted::new(vec![text("Read.")]));
    AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(tmp))
        .with_files_session(Some(FilesSession::parse(SESSION).unwrap()))
        .with_attachments(names)
        .ask(question)
        .await
        .unwrap();
    let request = &llm.requests()[0];
    let first = request.messages.iter().find(|m| m.role == "user").unwrap();
    first.content.clone().unwrap()
}

fn notes_path(home: &AssistantHome) -> PathBuf {
    home.stores_dir().join(TURN_FILES_LOG)
}

/// Why: after a rollback the older `ta` must read the whole log. One file
/// turn between plain turns, then several more turns: the old strict record
/// reads every line, and the notes are found by turn id.
#[tokio::test]
async fn the_record_before_this_one_reads_every_line() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    for (question, files) in [
        ("one", false),
        ("two", true),
        ("three", false),
        ("four", true),
        ("five", false),
        ("six", false),
    ] {
        turn(&tmp, &home, question, files).await;
    }
    let log = TurnLog::for_home(&home);
    let raw = std::fs::read_to_string(log.path()).unwrap();
    let old: Vec<RecordBefore> = raw
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|e| panic!("{e}: {line}")))
        .collect();
    let asked: Vec<&str> = old.iter().map(|r| r.question.as_str()).collect();
    assert_eq!(asked, ["one", "two", "three", "four", "five", "six"]);
    assert!(old.iter().all(|r| r.turn_id.is_some()));
    assert!(!raw.contains("notes.txt"), "{raw}");

    let mut turns = log.load().unwrap().turns;
    assert!(turns.iter().all(|t| t.attachments.is_empty()));
    fill(&log, &mut turns);
    let counts: Vec<usize> = turns.iter().map(|t| t.attachments.len()).collect();
    assert_eq!(counts, [0, 2, 0, 2, 0, 0]);
}

/// Why: the notes are a convenience. Absent, corrupt, unreadable or
/// unwritable, they cost the replayed file lines and never the ask or its log.
#[tokio::test]
async fn lost_notes_never_block_an_ask() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let notes = notes_path(&home);
    turn(&tmp, &home, "first", true).await;
    assert!(
        turn(&tmp, &home, "second", false)
            .await
            .contains("[earlier file: notes.txt")
    );

    std::fs::remove_file(&notes).unwrap();
    assert_eq!(turn(&tmp, &home, "third", false).await, "first");

    std::fs::write(&notes, b"\xff{not json\n{\"turn_id\":7}\n").unwrap();
    assert_eq!(turn(&tmp, &home, "fourth", false).await, "first");

    // A directory in its place: neither the read nor the write works.
    std::fs::remove_file(&notes).unwrap();
    std::fs::create_dir(&notes).unwrap();
    assert_eq!(turn(&tmp, &home, "fifth", true).await, "first");
    assert_eq!(TurnLog::for_home(&home).read().unwrap().len(), 5);
}

#[tokio::test]
async fn a_bad_line_costs_only_its_own_turn() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    turn(&tmp, &home, "first", true).await;
    turn(&tmp, &home, "second", true).await;
    let notes = notes_path(&home);
    let raw = std::fs::read_to_string(&notes).unwrap();
    let (_, kept) = raw.split_once('\n').unwrap();
    std::fs::write(&notes, format!("{{\"turn_id\":\n{kept}")).unwrap();
    let log = TurnLog::for_home(&home);
    let mut turns = log.load().unwrap().turns;
    fill(&log, &mut turns);
    assert!(turns[0].attachments.is_empty());
    assert_eq!(turns[1].attachments.len(), 2);
}
