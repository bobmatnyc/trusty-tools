//! Tests for [`super::every_question`] (#14108).

use std::path::{Path, PathBuf};

use serde_json::json;

use super::{ASKING, MAX_QUESTIONS, Questions, SharedTreeReply, every_question};
use crate::commands::pm_guard_bash::body_reading::{Reading, current};

/// Has a body, and an escape that may spell a brace, so every reading runs.
const COMMAND: &str = "f() { prog $'a'; }; f";

#[test]
fn the_questions_of_every_reading_are_kept() {
    let found = every_question(COMMAND, || {
        Ok(match current() {
            Reading::Separators => vec!["one", "two"],
            Reading::Bodies => vec!["two", "three"],
            _ => vec!["four"],
        })
    });
    assert_eq!(found, Ok(vec!["one", "two", "three", "four"]));
}

#[test]
fn a_refusal_ends_the_questions() {
    let found = every_question(COMMAND, || match current() {
        Reading::Separators | Reading::Bodies => Ok(vec!["one"]),
        _ => Err("no".to_owned()),
    });
    assert_eq!(found, Err("no".to_owned()));
}

#[test]
fn more_questions_than_the_hook_can_ask_are_refused() {
    let ask = |n: usize| every_question("prog", || Ok((0..n).collect::<Vec<_>>()));
    assert_eq!(ask(MAX_QUESTIONS).map(|q| q.len()), Ok(MAX_QUESTIONS));
    assert!(ask(MAX_QUESTIONS + 1).is_err_and(|why| why.contains("Split it")));
}

fn answered(name: &str) -> SharedTreeReply {
    SharedTreeReply::Answered(json!({"agents": [{"agent": name, "count": 1}], "total": 1}))
}

/// No daemon stands at this address, so only a kept reply can name a writer.
fn asked_before(reply: SharedTreeReply) -> Questions<'static> {
    let mut questions = Questions::new("http://127.0.0.1:1", "s-14108");
    questions.known.push((false, PathBuf::from("/a"), reply));
    questions
}

#[tokio::test]
async fn a_question_is_asked_once() {
    let mut questions = asked_before(answered("rust-engineer"));
    let payload = json!({});
    let found = questions.writers_in(&[Path::new("/a")], &payload).await;
    assert_eq!(found.map(|(live, _)| live.len()), Ok(1));
    // The same directory with every session counted is another question.
    let other = questions.ask(true, Path::new("/a"), &payload).await;
    assert!(!matches!(other, Ok(SharedTreeReply::Answered(_))));
    assert_eq!(questions.known.len(), 2);
}

#[tokio::test]
async fn no_question_is_asked_after_the_time() {
    let mut questions = asked_before(SharedTreeReply::Unanswered("timed out".to_owned()));
    questions.spent = ASKING;
    let payload = json!({});
    // The reply is kept, and it names nobody.
    let kept = questions.writers_in(&[Path::new("/a")], &payload).await;
    assert_eq!(kept.map(|(live, _)| live.len()), Ok(0));
    let new = questions.writers_in(&[Path::new("/b")], &payload).await;
    assert!(new.is_err_and(|why| why.contains("Split it")));
}
