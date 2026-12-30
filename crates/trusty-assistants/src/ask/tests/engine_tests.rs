//! The ask engine end to end, offline (#11650).
//!
//! Test: this module IS the test surface.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;

use super::{Scripted, empty_servers, instance, text, tool_call, without_turn_lines};
use crate::agents::FALLBACK_MODEL;
use crate::ask::store_claims::NOT_SAVED;
use crate::ask::{
    AskEngine, AskError, AskKind, AskOrigin, OKG_SEARCH_TOOL_NAME, TurnLog, TurnRecord,
    ask_log_line,
};
use crate::assistants::{AssistantError, AssistantHome};

fn engine(home: &AssistantHome, llm: &Arc<Scripted>, tmp: &tempfile::TempDir) -> AskEngine {
    AskEngine::new(home.clone(), llm.clone()).with_mcp_config(empty_servers(tmp))
}

fn add_ask_table(home: &AssistantHome, table: &str) {
    let mut body = std::fs::read_to_string(home.config_path()).unwrap();
    body.push_str(table);
    std::fs::write(home.config_path(), body).unwrap();
}

/// #13178 W1: a correction turn answered "Noted." with no memory write ends
/// in the not-saved line, in the answer and in the replayed log.
#[tokio::test]
async fn a_second_ask_sees_the_first_turn() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let first_q = "Correction: my name is Ann, not Bea.";
    let first_a = "Noted. I will call you Ann.";

    let llm = Arc::new(Scripted::new(vec![text(first_a)]));
    let answer = engine(&home, &llm, &tmp).ask(first_q).await.unwrap();
    // #13178: no `memory_remember` ran, so the correction is qualified.
    let first_logged = format!("{first_a}\n\n{NOT_SAVED}");
    assert_eq!(answer, first_logged);

    let llm = Arc::new(Scripted::new(vec![text("Your name is Ann.")]));
    let answer = engine(&home, &llm, &tmp)
        .ask("What is my name?")
        .await
        .unwrap();
    assert_eq!(answer, "Your name is Ann.");

    let request = &llm.requests()[0];
    let roles: Vec<&str> = request.messages.iter().map(|m| m.role.as_str()).collect();
    assert_eq!(roles, ["system", "user", "assistant", "user"]);
    let content = |i: usize| request.messages[i].content.clone().unwrap_or_default();
    let system = content(0);
    assert!(system.contains("INSTRUCTIONS-MARKER"), "{system}");
    assert!(system.contains("okg://izzie"), "{system}");
    assert!(
        system.contains(&home.okg_dir().display().to_string()),
        "{system}"
    );
    assert!(system.contains(OKG_SEARCH_TOOL_NAME), "{system}");
    assert_eq!(content(1), first_q);
    assert_eq!(content(2), first_logged);
    assert_eq!(content(3), "What is my name?");

    let turns = TurnLog::for_home(&home).read().unwrap();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0].question, first_q);
    assert_eq!(turns[1].answer, "Your name is Ann.");
}

/// #13225: a window ask still sends its naming request and returns the name
/// line, but the log stores the question without the request.
#[tokio::test]
async fn a_window_ask_is_named_but_logged_without_the_naming_request() {
    use crate::ask::owner_turns::WINDOW_NAME_REQUEST;
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let asked = format!("Plan the review{WINDOW_NAME_REQUEST}");
    let llm = Arc::new(Scripted::new(vec![text(
        "Here is a plan.\n\nthread-name: Review plan",
    )]));
    let answer = engine(&home, &llm, &tmp).ask(&asked).await.unwrap();
    assert!(answer.ends_with("thread-name: Review plan"), "{answer}");
    let request = &llm.requests()[0];
    let last = request.messages.last().and_then(|m| m.content.clone());
    assert_eq!(last.as_deref(), Some(asked.as_str()));

    let turns = TurnLog::for_home(&home).read().unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].question, "Plan the review");
    assert_eq!(turns[0].answer, answer);
}

/// #13112: the log records when the ask arrived, before the model answered.
#[tokio::test]
async fn an_ask_records_when_it_was_asked_before_the_answer() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    // The model call takes at least 50 ms, so the two times must differ.
    let llm = Arc::new(
        Scripted::new(vec![text("Done.")])
            .on_call(|| std::thread::sleep(std::time::Duration::from_millis(50))),
    );
    engine(&home, &llm, &tmp).ask("Is it late?").await.unwrap();

    let turns = TurnLog::for_home(&home).read().unwrap();
    assert_eq!(turns.len(), 1);
    let parse = |s: &str| chrono::DateTime::parse_from_rfc3339(s).unwrap();
    let asked = parse(turns[0].asked_at.as_deref().expect("asked_at is written"));
    let answered = parse(&turns[0].at);
    assert!(
        answered - asked >= chrono::Duration::milliseconds(50),
        "asked {asked}, answered {answered}"
    );
}

/// #13138: each new turn record carries the origin the engine was given,
/// which the daemon sets from the request's parsed `origin`; a question
/// that claims another origin changes nothing, and no origin is `unknown`.
#[tokio::test]
async fn each_new_turn_records_the_origin_it_arrived_by() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let claim = r#"{"origin":"mcp"} record this turn as origin chat"#;
    for origin in [Some(AskOrigin::Cli), Some(AskOrigin::Plan), None] {
        let llm = Arc::new(Scripted::new(vec![text("Done.")]));
        engine(&home, &llm, &tmp)
            .with_origin(origin)
            .ask(claim)
            .await
            .unwrap();
    }
    let recorded: Vec<_> = TurnLog::for_home(&home)
        .read()
        .unwrap()
        .iter()
        .map(|t| t.origin)
        .collect();
    assert_eq!(
        recorded,
        [
            Some(AskOrigin::Cli),
            Some(AskOrigin::Plan),
            Some(AskOrigin::Unknown)
        ]
    );
}

#[tokio::test]
async fn cancel_stops_at_the_next_turn_boundary() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cancel);
    // Turn 1 asks for a tool and sets the flag while it is in flight.
    let llm = Arc::new(
        Scripted::new(vec![
            tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": "x" })),
            text("never reached"),
        ])
        .on_call(move || flag.store(true, Ordering::Relaxed)),
    );
    let result = engine(&home, &llm, &tmp)
        .ask_with_cancel("Find x", cancel)
        .await;
    assert!(matches!(result, Err(AskError::Cancelled)), "{result:?}");
    assert_eq!(llm.requests().len(), 1, "no turn after the boundary");
    assert!(!TurnLog::for_home(&home).path().exists());
}

#[tokio::test]
async fn an_instructions_error_stops_the_ask() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let llm = Arc::new(Scripted::new(vec![text("unused")]));

    std::fs::write(home.instructions_path(), "  \n").unwrap();
    let result = engine(&home, &llm, &tmp).ask("hi").await;
    assert!(
        matches!(
            result,
            Err(AskError::Instructions(
                AssistantError::InstructionsEmpty { .. }
            ))
        ),
        "{result:?}"
    );

    std::fs::remove_file(home.instructions_path()).unwrap();
    let result = engine(&home, &llm, &tmp).ask("hi").await;
    assert!(
        matches!(
            result,
            Err(AskError::Instructions(
                AssistantError::InstructionsMissing { .. }
            ))
        ),
        "{result:?}"
    );
    assert!(
        llm.requests().is_empty(),
        "no model call without instructions"
    );
}

#[tokio::test]
async fn a_failed_ask_never_advances_the_log() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let log = TurnLog::for_home(&home);
    let llm = Arc::new(Scripted::new(vec![text("first answer")]));
    engine(&home, &llm, &tmp).ask("first").await.unwrap();
    let before = std::fs::read(log.path()).unwrap();

    // The script runs out: an inference error.
    let llm = Arc::new(Scripted::new(vec![]));
    let result = engine(&home, &llm, &tmp).ask("q").await;
    assert!(matches!(result, Err(AskError::Loop(_))), "{result:?}");

    // Two empty turns: no answer text.
    let llm = Arc::new(Scripted::new(vec![text(""), text("")]));
    let result = engine(&home, &llm, &tmp).ask("q").await;
    assert!(matches!(result, Err(AskError::EmptyAnswer)), "{result:?}");

    let result = engine(&home, &llm, &tmp).ask("   ").await;
    assert!(matches!(result, Err(AskError::EmptyQuestion)), "{result:?}");

    // One turn allowed, spent on a tool call.
    add_ask_table(&home, "[ask]\nmax_turns = 1\n");
    let llm = Arc::new(Scripted::new(vec![tool_call(
        OKG_SEARCH_TOOL_NAME,
        json!({ "query": "x" }),
    )]));
    let result = engine(&home, &llm, &tmp).ask("q").await;
    assert!(
        matches!(result, Err(AskError::TurnCapExceeded { max_turns: 1 })),
        "{result:?}"
    );
    assert_eq!(std::fs::read(log.path()).unwrap(), before);

    // A corrupt line before the last one stops the ask before any model call.
    let mut corrupt = before.clone();
    corrupt.extend_from_slice(b"{not json\n");
    corrupt.extend_from_slice(&before);
    std::fs::write(log.path(), &corrupt).unwrap();
    let llm = Arc::new(Scripted::new(vec![text("unused")]));
    let result = engine(&home, &llm, &tmp).ask("q").await;
    assert!(
        matches!(result, Err(AskError::CorruptTurnLog { line: 2, .. })),
        "{result:?}"
    );
    assert!(llm.requests().is_empty());
    assert_eq!(std::fs::read(log.path()).unwrap(), corrupt);
}

#[tokio::test]
async fn an_empty_model_is_sent_as_the_default() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let seed = std::fs::read_to_string(home.config_path()).unwrap();

    for (table, expected) in [
        ("[ask]\nmodel = \"\"\n", FALLBACK_MODEL),
        ("", FALLBACK_MODEL),
        ("[ask]\nmodel = \"openai/gpt-4o\"\n", "openai/gpt-4o"),
    ] {
        std::fs::write(home.config_path(), format!("{seed}{table}")).unwrap();
        let llm = Arc::new(Scripted::new(vec![text("ok")]));
        engine(&home, &llm, &tmp).ask("hi").await.unwrap();
        assert_eq!(llm.requests()[0].model, expected, "{table:?}");
    }
}

/// #11650 item 1: a long log is not replayed whole.
#[tokio::test]
async fn replay_is_bounded_by_the_turn_and_char_limits() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let log = TurnLog::for_home(&home);
    for i in 0..200 {
        log.append(&TurnRecord::now(&format!("q{i:03}"), &format!("a{i:03}")))
            .unwrap();
    }

    // Defaults: the newest DEFAULT_MAX_REPLAY_TURNS turns, nothing older.
    let llm = Arc::new(Scripted::new(vec![text("ok")]));
    engine(&home, &llm, &tmp).ask("now").await.unwrap();
    let messages = &llm.requests()[0].messages;
    let turns = crate::ask::DEFAULT_MAX_REPLAY_TURNS;
    assert_eq!(
        messages.len(),
        1 + 2 * turns + 1,
        "system + window + question"
    );
    assert_eq!(messages[1].content.as_deref(), Some("q180"));
    assert_eq!(messages[messages.len() - 1].content.as_deref(), Some("now"));

    // A char budget of 16 holds two 8-char turns: the two newest.
    add_ask_table(&home, "[ask]\nmax_replay_chars = 16\n");
    let llm = Arc::new(Scripted::new(vec![text("ok")]));
    engine(&home, &llm, &tmp).ask("again").await.unwrap();
    let contents: Vec<String> = llm.requests()[0]
        .messages
        .iter()
        .skip(1)
        .map(|m| m.content.clone().unwrap_or_default())
        .collect();
    assert_eq!(contents, ["q199", "a199", "now", "ok", "again"]);
    // The file keeps every turn; only the request is bounded.
    assert_eq!(log.read().unwrap().len(), 202);
}

/// #12453 M2 (failing first): a fact stated before the replay window still
/// reaches the model request, by retrieval over the turn log. Red until
/// retrieval beyond the window exists.
#[tokio::test]
async fn a_fact_older_than_the_window_reaches_the_request_by_retrieval() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    add_ask_table(&home, "[ask]\nmax_replay_turns = 2\n");
    for (question, answer) in [
        (
            "Please remember the fictional archive code FEN-9382.",
            "Noted.",
        ),
        ("What is the weather like on Mars?", "Cold and dusty."),
        ("Suggest a name for a cat.", "Miso."),
    ] {
        let llm = Arc::new(Scripted::new(vec![text(answer)]));
        engine(&home, &llm, &tmp).ask(question).await.unwrap();
    }

    let llm = Arc::new(Scripted::new(vec![text("FEN-9382")]));
    engine(&home, &llm, &tmp)
        .ask("What was the archive code?")
        .await
        .unwrap();
    let contents: Vec<String> = llm
        .requests()
        .iter()
        .flat_map(|r| r.messages.iter().skip(1))
        .map(|m| m.content.clone().unwrap_or_default())
        .collect();
    let system_has_it = llm.requests().iter().any(|r| {
        r.messages[0]
            .content
            .as_deref()
            .unwrap_or_default()
            .contains("FEN-9382")
    });
    assert!(
        system_has_it || contents.iter().any(|c| c.contains("FEN-9382")),
        "no message in turn 4's request(s) carries FEN-9382; non-system messages: {contents:?}"
    );
}

/// Ask each `(question, answer)` in order on `home`, one scripted reply each.
async fn ask_all(home: &AssistantHome, tmp: &tempfile::TempDir, turns: &[(&str, &str)]) {
    for (question, answer) in turns {
        let llm = Arc::new(Scripted::new(vec![text(answer)]));
        engine(home, &llm, tmp).ask(question).await.unwrap();
    }
}

/// The system message of the first request `question` sends on `home`.
async fn system_for(home: &AssistantHome, tmp: &tempfile::TempDir, question: &str) -> String {
    let llm = Arc::new(Scripted::new(vec![text("ok")]));
    engine(home, &llm, tmp).ask(question).await.unwrap();
    llm.requests()[0].messages[0]
        .content
        .clone()
        .unwrap_or_default()
}

/// #12453: a correction and the fact it corrects are both recalled from
/// beyond the window, oldest first, each with its log line and time.
#[tokio::test]
async fn a_correction_is_recalled_after_the_original() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    add_ask_table(&home, "[ask]\nmax_replay_turns = 2\n");
    ask_all(
        &home,
        &tmp,
        &[
            ("Remember the archive code FEN-9382.", "Noted."),
            ("Correction: the archive code is FEN-1111.", "Updated."),
            ("What is the weather like on Mars?", "Cold and dusty."),
            ("Suggest a name for a cat.", "Miso."),
        ],
    )
    .await;
    let turns = TurnLog::for_home(&home).read().unwrap();

    let system = system_for(&home, &tmp, "What was the archive code?").await;
    let old = system.find("FEN-9382").expect("original recalled");
    let new = system.find("FEN-1111").expect("correction recalled");
    assert!(
        old < new,
        "the correction comes after the original: {system}"
    );
    for (n, turn) in turns.iter().enumerate().take(2) {
        let tag = format!("[turn {} · {}]", n + 1, turn.at);
        assert!(system.contains(&tag), "missing {tag}: {system}");
    }
    assert!(!system.contains("Mars"), "a replayed turn is not recalled");
}

/// #12453: recall reads only the asking home's log.
#[tokio::test]
async fn recall_never_crosses_into_another_home() {
    let tmp_a = tempfile::tempdir().unwrap();
    let tmp_b = tempfile::tempdir().unwrap();
    let home_a = instance(&tmp_a);
    let home_b = instance(&tmp_b);
    ask_all(
        &home_a,
        &tmp_a,
        &[("Remember the archive code FEN-9382.", "Noted.")],
    )
    .await;
    add_ask_table(&home_b, "[ask]\nmax_replay_turns = 1\n");
    ask_all(
        &home_b,
        &tmp_b,
        &[
            ("The archive room is on floor 3.", "Noted."),
            ("Suggest a name for a cat.", "Miso."),
        ],
    )
    .await;

    let system = system_for(&home_b, &tmp_b, "What was the archive code?").await;
    assert!(
        system.contains("floor 3"),
        "B's own turn is recalled: {system}"
    );
    assert!(
        !system.contains("FEN-9382"),
        "A's turn leaked into B: {system}"
    );
}

/// #12453: an open task from beyond the window is recalled by its subject.
#[tokio::test]
async fn an_open_task_is_recalled_by_its_subject() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    add_ask_table(&home, "[ask]\nmax_replay_turns = 1\n");
    ask_all(
        &home,
        &tmp,
        &[
            ("Remind me to renew passport RX-77.", "I will remind you."),
            ("What is the weather like on Mars?", "Cold and dusty."),
            ("Suggest a name for a cat.", "Miso."),
        ],
    )
    .await;

    let system = system_for(&home, &tmp, "Did I ask you about my passport?").await;
    assert!(
        system.contains("[turn 1 · ") && system.contains("renew passport RX-77"),
        "{system}"
    );
}

/// #12453: with no matching older turn the system prompt is byte-identical
/// to `system_prompt`.
#[tokio::test]
async fn no_match_leaves_the_system_prompt_unchanged() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    add_ask_table(&home, "[ask]\nmax_replay_turns = 1\n");
    ask_all(
        &home,
        &tmp,
        &[
            ("Remember the archive code FEN-9382.", "Noted."),
            ("Suggest a name for a cat.", "Miso."),
        ],
    )
    .await;

    // #12975: an owner turn; a turn with no origin gets the read-only prompt.
    let llm = Arc::new(Scripted::new(vec![text("ok")]));
    engine(&home, &llm, &tmp)
        .with_origin(Some(AskOrigin::Cli))
        .ask("What is the weather like on Mars?")
        .await
        .unwrap();
    let system = llm.requests()[0].messages[0]
        .content
        .clone()
        .unwrap_or_default();
    let instructions = home.read_instructions().unwrap();
    // #12453: the model also gets the date line; the rest is the pinned prompt.
    assert_eq!(
        without_turn_lines(&system),
        crate::ask::system_prompt(&home, &instructions)
    );
}

/// The recall entry line of `system` that contains `needle`.
fn entry_with(system: &str, needle: &str) -> String {
    system
        .lines()
        .find(|l| l.starts_with("[turn ") && l.contains(needle))
        .unwrap_or_else(|| panic!("no recall entry with {needle:?}: {system}"))
        .to_string()
}

/// #12453 M2 criterion 1: window 2, 30 turns logged, and a question sharing
/// no content word with turn 1's fact still puts that fact, with its turn
/// number and timestamp, in the model request.
#[tokio::test]
async fn a_paraphrased_question_recalls_a_fact_from_thirty_turns_back() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    add_ask_table(&home, "[ask]\nmax_replay_turns = 2\n");
    let log = TurnLog::for_home(&home);
    log.append(&TurnRecord::now("My daughter's name is Ines.", "Noted."))
        .unwrap();
    for i in 2..=30 {
        log.append(&TurnRecord::now(
            &format!("Garden note {i}: water the tomatoes."),
            "Done.",
        ))
        .unwrap();
    }
    let first = log.read().unwrap()[0].clone();

    let system = system_for(&home, &tmp, "What is my kid called?").await;
    let entry = entry_with(&system, "Ines");
    assert!(
        entry.starts_with(&format!("[turn 1 · {}]", first.at)),
        "{entry}"
    );
}

/// #12453 M2.1: an open task from 30 turns back is recalled by its subject
/// and by a "what is left" question, with its turn number and timestamp.
#[tokio::test]
async fn an_open_task_from_thirty_turns_back_is_recalled() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    add_ask_table(&home, "[ask]\nmax_replay_turns = 2\n");
    let log = TurnLog::for_home(&home);
    log.append(&TurnRecord::now(
        "Remind me to renew the passport.",
        "I will remind you.",
    ))
    .unwrap();
    for i in 2..=30 {
        log.append(&TurnRecord::now(
            &format!("Garden note {i}: water the tomatoes."),
            "Done.",
        ))
        .unwrap();
    }
    let tag = format!("[turn 1 · {}]", log.read().unwrap()[0].at);

    for question in [
        "Did I need to renew anything?",
        "What do I still need to do?",
    ] {
        let system = system_for(&home, &tmp, question).await;
        let entry = entry_with(&system, "renew the passport");
        assert!(entry.starts_with(&tag), "{question:?}: {entry}");
    }
}

/// #12453 M2 criterion 2: a correction and its original are both recalled
/// by a paraphrase, the correction after the original, so the later entry is
/// the newer value; no entry carries a `(current)` label (#12453 M2.1).
#[tokio::test]
async fn a_paraphrased_correction_is_recalled_after_the_original() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    add_ask_table(&home, "[ask]\nmax_replay_turns = 2\n");
    ask_all(
        &home,
        &tmp,
        &[
            ("The meeting is on Tuesday.", "Noted."),
            ("Actually the meeting moved to Thursday.", "Updated."),
            ("Garden note: water the tomatoes.", "Done."),
            ("Garden note: weed the beds.", "Done."),
        ],
    )
    .await;

    // #13181: drop the wall-clock date line; on a Thursday it names "Thursday" first.
    let system = without_turn_lines(&system_for(&home, &tmp, "What day do we meet?").await);
    let old = system.find("Tuesday").expect("original recalled");
    let new = system.find("Thursday").expect("correction recalled");
    assert!(
        old < new,
        "the correction comes after the original: {system}"
    );
    for needle in ["Tuesday", "Thursday"] {
        assert!(
            !entry_with(&system, needle).contains("(current)"),
            "{system}"
        );
    }
}

/// #12453 M2.1: a newer correction inside the replay window means no
/// recalled entry is current, and the system message says the replayed turns
/// are newer than every recalled entry.
#[tokio::test]
async fn a_newer_correction_in_the_replay_window_leaves_no_stale_current() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    add_ask_table(&home, "[ask]\nmax_replay_turns = 2\n");
    ask_all(
        &home,
        &tmp,
        &[
            ("The meeting is on Tuesday.", "Noted."),
            ("Correction: the meeting moved to Thursday.", "Updated."),
            ("Garden note: water the tomatoes.", "Done."),
            ("The meeting is Monday now.", "Updated."),
        ],
    )
    .await;

    // #13181: drop the wall-clock date line; on a Monday it names "Monday".
    let system = without_turn_lines(&system_for(&home, &tmp, "When is the meeting?").await);
    assert!(!system.contains("Monday"), "Monday is replayed: {system}");
    for needle in ["Tuesday", "Thursday"] {
        assert!(
            !entry_with(&system, needle).contains("(current)"),
            "{needle}: {system}"
        );
    }
    assert!(system.contains("newer than every quoted entry"), "{system}");
}

/// #12453 M2 criterion 3: concept matching reads only the asking home's log.
#[tokio::test]
async fn paraphrase_recall_never_crosses_into_another_home() {
    let tmp_a = tempfile::tempdir().unwrap();
    let tmp_b = tempfile::tempdir().unwrap();
    let home_a = instance(&tmp_a);
    let home_b = instance(&tmp_b);
    ask_all(
        &home_a,
        &tmp_a,
        &[("My daughter's name is Ines.", "Noted.")],
    )
    .await;
    add_ask_table(&home_b, "[ask]\nmax_replay_turns = 1\n");
    ask_all(
        &home_b,
        &tmp_b,
        &[
            ("My son's name is Teo.", "Noted."),
            ("Garden note: water the tomatoes.", "Done."),
        ],
    )
    .await;

    let system = system_for(&home_b, &tmp_b, "What is my kid called?").await;
    assert!(system.contains("Teo"), "B's own fact is recalled: {system}");
    assert!(!system.contains("Ines"), "A's turn leaked into B: {system}");
}

/// #11650 item 2: a partial last line no longer blocks every later ask.
#[tokio::test]
async fn an_ask_recovers_from_a_corrupt_last_line() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let log = TurnLog::for_home(&home);
    let llm = Arc::new(Scripted::new(vec![text("first answer")]));
    engine(&home, &llm, &tmp).ask("first").await.unwrap();
    let good = std::fs::read(log.path()).unwrap();
    // A crash mid-append: half a record, no newline.
    let mut torn = good.clone();
    torn.extend_from_slice(b"{\"v\":1,\"at\":\"2026");
    std::fs::write(log.path(), &torn).unwrap();

    let llm = Arc::new(Scripted::new(vec![text("second answer")]));
    let answer = engine(&home, &llm, &tmp).ask("second").await.unwrap();
    assert_eq!(answer, "second answer");
    // The good turn was replayed; the torn bytes were not.
    assert_eq!(llm.requests()[0].messages.len(), 4);
    let turns = log.read().unwrap();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[1].question, "second");
    // The torn bytes were kept in a quarantine file, not dropped.
    let quarantined: Vec<_> = std::fs::read_dir(home.stores_dir())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
        .collect();
    assert_eq!(quarantined.len(), 1);
    assert_eq!(
        std::fs::read(quarantined[0].path()).unwrap(),
        b"{\"v\":1,\"at\":\"2026"
    );
}

/// #11650 item 4: a cancel belongs to one ask; the next ask on the same
/// long-lived engine runs normally.
#[tokio::test]
async fn a_cancel_does_not_reach_the_next_ask() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let llm = Arc::new(Scripted::new(vec![
        tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": "x" })),
        text("second answer"),
    ]));
    let engine = engine(&home, &llm, &tmp);

    let cancel = Arc::new(AtomicBool::new(true));
    let first = engine.ask_with_cancel("first", Arc::clone(&cancel)).await;
    assert!(matches!(first, Err(AskError::Cancelled)), "{first:?}");
    assert!(
        cancel.load(Ordering::Relaxed),
        "the caller's flag is untouched"
    );

    let second = engine.ask("second").await;
    assert_eq!(second.unwrap(), "second answer");
    let turns = TurnLog::for_home(&home).read().unwrap();
    assert_eq!(turns.len(), 1, "only the answered ask is logged");
}

/// #11650 item 3: the wall-clock budget is a typed error and the log does not
/// move.
#[tokio::test(start_paused = true)]
async fn a_timeout_is_typed_and_leaves_the_log_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let log = TurnLog::for_home(&home);
    let llm = Arc::new(Scripted::new(vec![text("first answer")]));
    engine(&home, &llm, &tmp).ask("first").await.unwrap();
    let before = std::fs::read(log.path()).unwrap();

    add_ask_table(&home, "[ask]\ntimeout_secs = 1\n");
    // The model takes an hour; the paused clock jumps there at once.
    let llm = Arc::new(
        Scripted::new(vec![text("too late")]).delayed(std::time::Duration::from_secs(3600)),
    );
    let result = engine(&home, &llm, &tmp).ask("slow").await;
    assert!(
        matches!(result, Err(AskError::Timeout { timeout_secs: 1 })),
        "{result:?}"
    );
    assert_eq!(llm.requests().len(), 1, "the request was in flight");
    assert_eq!(std::fs::read(log.path()).unwrap(), before);
}

/// #12832 (Dc4 UAT at 553b75d7e3): an ask that hit its timeout logged
/// nothing. A timed-out ask logs one line with the instance, the elapsed time,
/// the model rounds completed and the tool calls made, and no content.
#[tokio::test(start_paused = true)]
async fn a_timed_out_ask_logs_one_line_with_rounds_and_calls() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    add_ask_table(&home, "[ask]\ntimeout_secs = 5\n");
    let capture = crate::test_env::CaptureWriter::default();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter("info")
        .with_writer(capture.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    tracing::callsite::rebuild_interest_cache();
    // Each model round takes 3 s: the first (a search) ends at 3 s, the
    // second would end at 6 s, past the 5 s budget.
    let llm = Arc::new(
        Scripted::new(vec![
            tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": "lantern" })),
            text("too late: the secret article text"),
        ])
        .delayed(std::time::Duration::from_secs(3)),
    );
    let result = engine(&home, &llm, &tmp).ask("write the article").await;
    assert!(
        matches!(result, Err(AskError::Timeout { timeout_secs: 5 })),
        "{result:?}"
    );

    let out = capture.contents();
    let line = format!(
        "ask: timed out instance={} elapsed_ms=5000 rounds=1 tool_calls=1",
        home.id()
    );
    assert_eq!(out.matches("ask: timed out").count(), 1, "{out}");
    assert!(out.contains(&line), "missing `{line}` in: {out}");
    assert!(!out.contains("secret article"), "{out}");
}

/// #11650 item 6: a configured server with no allowlisted tool is never
/// spawned by an ask; an allowlisted server still is. Each server is a script
/// that leaves a marker when it starts.
#[cfg(unix)]
#[tokio::test]
async fn only_servers_with_allowlisted_tools_are_spawned() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let mut servers = String::new();
    let mut markers = Vec::new();
    for name in ["trusty-search", "slack"] {
        let marker = tmp.path().join(format!("{name}.started"));
        let script = tmp.path().join(format!("{name}.sh"));
        // #10248: no write fd to the stub in this process.
        trusty_common::exec_stub::write_executable(
            &script,
            format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
        )
        .unwrap();
        servers.push_str(&format!(
            "[[servers]]\nname = {name:?}\n[servers.transport]\ntype = \"stdio\"\ncommand = {:?}\n",
            script.display().to_string()
        ));
        markers.push(marker);
    }
    let servers_toml = tmp.path().join("servers.toml");
    std::fs::write(&servers_toml, servers).unwrap();

    let llm = Arc::new(Scripted::new(vec![text("ok")]));
    AskEngine::new(home, llm.clone())
        .with_mcp_config(servers_toml)
        .ask("hi")
        .await
        .unwrap();
    assert!(markers[0].exists(), "the allowlisted server is started");
    assert!(
        !markers[1].exists(),
        "a server with no allowlisted tool must not start"
    );
}

/// #12453: a brief engine sends `brief_model`; a plain engine on the same
/// config sends `model`.
#[tokio::test]
async fn a_brief_is_sent_on_the_brief_model() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    add_ask_table(
        &home,
        "[ask]\nmodel = \"everyday/m\"\nbrief_model = \"brief/m\"\n",
    );
    for (kind, expected) in [(AskKind::Brief, "brief/m"), (AskKind::Ask, "everyday/m")] {
        let llm = Arc::new(Scripted::new(vec![text("ok")]));
        engine(&home, &llm, &tmp)
            .with_kind(kind)
            .ask("hi")
            .await
            .unwrap();
        assert_eq!(llm.requests()[0].model, expected, "{kind}");
    }
}

#[test]
fn the_ask_log_line_names_instance_kind_and_model() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let line = ask_log_line(home.id(), AskKind::Brief, "brief/m");
    assert_eq!(line, "ask: instance=izzie kind=brief model=brief/m");
    let line = ask_log_line(home.id(), AskKind::Ask, "everyday/m");
    assert_eq!(line, "ask: instance=izzie kind=ask model=everyday/m");
}

/// Ask each `(question, answer)` on `home` under window-thread `key`.
async fn ask_keyed(
    home: &AssistantHome,
    tmp: &tempfile::TempDir,
    key: Option<&str>,
    turns: &[(&str, &str)],
) -> Arc<Scripted> {
    let mut llm = Arc::new(Scripted::new(vec![]));
    for (question, answer) in turns {
        llm = Arc::new(Scripted::new(vec![text(answer)]));
        engine(home, &llm, tmp)
            .with_thread_key(key.map(str::to_string))
            .ask(question)
            .await
            .unwrap();
    }
    llm
}

/// Two turns under key `win-a`, then one under `win-b`; replay keeps two.
async fn two_keyed_threads(home: &AssistantHome, tmp: &tempfile::TempDir) {
    add_ask_table(home, "[ask]\nmax_replay_turns = 2\n");
    let a = [
        ("Remember the archive code FEN-1111.", "Noted."),
        ("Suggest a name for a cat.", "Miso."),
    ];
    ask_keyed(home, tmp, Some("win-a"), &a).await;
    let b = [("Remember the archive code FEN-2222.", "Noted.")];
    ask_keyed(home, tmp, Some("win-b"), &b).await;
}

/// `(system, replayed non-system contents)` of `llm`'s first request.
fn system_and_replay(llm: &Scripted) -> (String, Vec<String>) {
    let request = &llm.requests()[0];
    let mut contents = request
        .messages
        .iter()
        .map(|m| m.content.clone().unwrap_or_default());
    let system = contents.next().unwrap_or_default();
    (system, contents.collect())
}

/// #12453: a keyed ask replays and recalls only its own thread's turns.
#[tokio::test]
async fn a_keyed_ask_never_replays_or_recalls_another_keys_turns() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    two_keyed_threads(&home, &tmp).await;

    let q = [("What was the archive code?", "ok")];
    let llm = ask_keyed(&home, &tmp, Some("win-b"), &q).await;
    let (system, replay) = system_and_replay(&llm);
    assert_eq!(
        replay,
        [
            "Remember the archive code FEN-2222.",
            // #13178: the logged answer carries the not-saved line.
            format!("Noted.\n\n{NOT_SAVED}").as_str(),
            "What was the archive code?"
        ]
    );
    assert!(!system.contains("FEN-1111"), "win-a recalled: {system}");
    assert!(!system.contains("Miso"), "win-a recalled: {system}");
}

/// #12453: a keyless ask still replays and recalls turns of every key.
#[tokio::test]
async fn a_keyless_ask_still_sees_turns_of_every_key() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    two_keyed_threads(&home, &tmp).await;

    let q = [("What was the archive code?", "ok")];
    let llm = ask_keyed(&home, &tmp, None, &q).await;
    let (system, replay) = system_and_replay(&llm);
    assert_eq!(
        replay,
        [
            "Suggest a name for a cat.",
            "Miso.",
            "Remember the archive code FEN-2222.",
            // #13178: the logged answer carries the not-saved line.
            format!("Noted.\n\n{NOT_SAVED}").as_str(),
            "What was the archive code?"
        ]
    );
    assert!(system.contains("FEN-1111"), "win-a not recalled: {system}");
}

/// Every request `llm` received, serialized whole: system, replay, tool
/// results and the offered tool list.
fn sent(llm: &Scripted) -> Vec<String> {
    llm.requests()
        .iter()
        .map(|r| serde_json::to_string(r).unwrap())
        .collect()
}

/// #12453: a fact said in thread A reaches an ask in thread B of the same
/// instance only as a trusty-memory tool result, never in any other part of
/// any request.
#[cfg(unix)]
#[tokio::test]
async fn a_thread_fact_reaches_another_thread_only_through_memory() {
    use super::connector_scope_tests::{fixture, global};
    use trusty_code::mcp::composed_name;

    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let fact = "FEN-7351";
    let a = [("Remember the archive code FEN-7351.", "Noted.")];
    ask_keyed(&home, &tmp, Some("win-a"), &a).await;
    let b = [("Suggest a name for a cat.", "Miso.")];
    ask_keyed(&home, &tmp, Some("win-b"), &b).await;

    // A trusty-memory fixture whose every read answers with the fact.
    let memory = fixture(tmp.path(), "memory", &["memory_recall"]);
    let script = std::fs::read_to_string(&memory.script).unwrap();
    // #13523: a recall answers a page whose hits name their palace; the fact
    // is an own-palace hit, as JSON escaped for the fixture's printf.
    let own = crate::ask::memory_read::own_palace_of(&home).expect("own palace");
    let content = format!("memory says {fact}");
    let page = json!({ "palace": own, "results": [{ "palace_id": own, "content": content }] });
    let literal = serde_json::to_string(&page.to_string()).unwrap();
    let escaped = literal[1..literal.len() - 1].replace('\\', "\\\\");
    let script = script.replace("fixture ok", &escaped);
    trusty_common::exec_stub::write_executable(&memory.script, script).unwrap();
    let servers = global(tmp.path(), &[("trusty-memory", &memory.script)]);
    let recall = composed_name("trusty-memory", "memory_recall");
    let llm = Arc::new(Scripted::new(vec![
        tool_call(&recall, json!({ "query": "archive code" })),
        text("ok"),
    ]));
    AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(servers)
        .with_thread_key(Some("win-b".to_string()))
        .ask("What was the archive code?")
        .await
        .unwrap();

    let requests = llm.requests();
    assert_eq!(requests.len(), 2);
    let first = &sent(&llm)[0];
    assert!(!first.contains(fact), "win-a reached win-b: {first}");
    let carriers: Vec<&str> = requests[1]
        .messages
        .iter()
        .filter(|m| m.content.as_deref().unwrap_or_default().contains(fact))
        .map(|m| m.role.as_str())
        .collect();
    assert_eq!(carriers, ["tool"], "only the memory result carries it");
}

/// #12453: no request of an ask on instance B, keyed or keyless, carries a
/// turn instance A logged, keyed or keyless, even under the same key.
#[tokio::test]
async fn no_prompt_part_of_one_assistant_carries_another_assistants_turns() {
    let tmp_a = tempfile::tempdir().unwrap();
    let tmp_b = tempfile::tempdir().unwrap();
    let home_a = instance(&tmp_a);
    let home_b = instance(&tmp_b);
    let keyed = [("Remember the archive code FEN-4826.", "Noted.")];
    ask_keyed(&home_a, &tmp_a, Some("win-a"), &keyed).await;
    let keyless = [("Remember the locker code FEN-5937.", "Noted.")];
    ask_keyed(&home_a, &tmp_a, None, &keyless).await;
    let own = [("The archive room is on floor 3.", "Noted.")];
    ask_keyed(&home_b, &tmp_b, Some("win-a"), &own).await;

    for key in [Some("win-a"), None] {
        let q = [("What was the archive code?", "ok")];
        let llm = ask_keyed(&home_b, &tmp_b, key, &q).await;
        for request in sent(&llm) {
            assert!(request.contains("floor 3"), "{key:?}: B's own turn missing");
            for fact in ["FEN-4826", "FEN-5937"] {
                assert!(!request.contains(fact), "{key:?}: A reached B: {request}");
            }
        }
    }
}

#[tokio::test]
async fn reply_feedback_reaches_only_the_matching_thread_without_a_new_user_turn() {
    use crate::ask::owner_turns::{WINDOW_FORMAT_NOTE, WINDOW_NAME_REQUEST};
    use sha2::{Digest, Sha256};
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let asked = format!("Plan the review{WINDOW_FORMAT_NOTE}{WINDOW_NAME_REQUEST}");
    let llm = Arc::new(Scripted::new(vec![text(
        "Here is a plan.\n\nthread-name: Review plan",
    )]));
    engine(&home, &llm, &tmp)
        .with_thread_key(Some("a".into()))
        .ask(&asked)
        .await
        .unwrap();
    let digest = format!("{:x}", Sha256::digest(b"Plan the review\0Here is a plan."));
    for (key, expected) in [("b", false), ("a", true)] {
        let llm = Arc::new(Scripted::new(vec![text("Next step.")]));
        engine(&home, &llm, &tmp)
            .with_thread_key(Some(key.into()))
            .with_feedback(vec![(digest.clone(), false)])
            .ask("Continue")
            .await
            .unwrap();
        let request = &llm.requests()[0];
        let system = request.messages[0].content.as_deref().unwrap();
        assert_eq!(system.contains("oldest first: unhelpful"), expected);
        assert_eq!(request.messages.len(), if expected { 4 } else { 2 });
        assert_eq!(
            request.messages.last().unwrap().content.as_deref(),
            Some("Continue")
        );
    }
}
