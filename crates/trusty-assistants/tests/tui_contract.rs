//! The terminal view model on JSON captured from the chat server (#12453 I6).
//!
//! Why: the web page and `ta tui` render from the same server JSON. The
//! fixture `tests/fixtures/chat_contract.json` was captured from the
//! prototype server's real routes in mock mode; the Python test
//! `prototype/chat/test_tui_contract.py` fails when the server's output
//! leaves its shape, and this test fails when the terminal stops reading it,
//! so the two cannot drift apart.
//! What: parses every captured response into the `tui::model` types, then
//! checks what the view model makes of them: the folded and open turn, the
//! produced text file and image rows, the result prose, the two threads
//! views, the project line and the stream replayed through the app.
//! Test: this file IS the test.

// #11632: installs the process-start HOME sandbox in this test binary.
mod common;

use serde_json::Value;
use trusty_assistants::tui::app::{App, Effect, Msg};
use trusty_assistants::tui::model::{
    AssistantList, ProjectList, StreamEvent, Thread, ThreadList, ThreadSummary, TurnStarted,
};
use trusty_assistants::tui::view::{ListRow, ListTab, Target, Tone, list_rows, turn_lines};

const FIXTURE: &str = include_str!("fixtures/chat_contract.json");

fn fixture() -> Value {
    serde_json::from_str(FIXTURE).expect("the fixture is JSON")
}

fn parse<T: serde::de::DeserializeOwned>(key: &str) -> T {
    serde_json::from_value(fixture()[key].clone()).unwrap_or_else(|e| panic!("{key}: {e}"))
}

fn stream(key: &str) -> Vec<StreamEvent> {
    fixture()[key]
        .as_array()
        .expect("a stream is a list")
        .iter()
        .map(|r| {
            let event = r["event"].as_str().expect("event");
            StreamEvent::from_record(event, &r["data"].to_string())
                .unwrap_or_else(|| panic!("unread event {event}"))
        })
        .collect()
}

#[test]
fn the_fixture_parses_into_the_view_types() {
    let assistants: AssistantList = parse("assistants");
    assert_eq!(assistants.default, "mock-a");
    let list: ThreadList = parse("threads");
    assert_eq!(list.threads.len(), 3);
    let _: ThreadSummary = parse("child");
    let _: ThreadSummary = parse("project_set");
    let _: TurnStarted = parse("turn_started");
    let projects: ProjectList = parse("projects");
    assert!(projects.projects.contains(&"Unsorted".to_string()));
    let a: Thread = parse("thread_a");
    assert_eq!(a.turns.len(), 1);
}

#[test]
fn the_fixture_turn_renders_folded_then_open() {
    let a: Thread = parse("thread_a");
    let turn = &a.turns[0];
    let closed = turn_lines(turn, "Mock A", false);
    let text: Vec<&str> = closed.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(
        text,
        [
            "[attachment] agenda.md",
            "What is on this week?",
            "Mock A",
            "▸ Worked for 1s",
            "weekly-plan.md",
            "  │ # Weekly plan (synthetic)",
            "  │ ",
            "  │ - Tuesday: placeholder entry",
            "  │ - Wednesday: placeholder entry",
            "  │ - Friday: placeholder entry",
            "  │ - Note: fixture text only",
            "I also found one note about the weekly plan. Do you want a short summary of it?",
            "",
        ]
    );
    assert!(closed[0].right && closed[1].right && !closed[2].right);
    assert_eq!(closed[3].target, Some(Target::Fold(turn.turn_id.clone())));
    let file = &closed[4];
    assert_eq!(file.tone, Tone::File);
    assert_eq!(file.link.as_deref(), Some(turn.files[0].url.as_str()));
    // the name line never reaches the transcript
    assert!(closed.iter().all(|l| !l.text.contains("thread-name")));

    let open = turn_lines(turn, "Mock A", true);
    let steps: Vec<&str> = open
        .iter()
        .filter(|l| l.tone == Tone::Step)
        .map(|l| l.text.as_str())
        .collect();
    assert_eq!(
        steps,
        [
            "    Sure. Let me check the schedule first.",
            "    Tool step 1 · done · 1s",
            "    You have three entries this week. The first one is on Tuesday morning. ",
            "    Tool step 2 · done · 1s",
        ]
    );
    assert_eq!(open[3].text, "▾ Worked for 1s");
}

#[test]
fn the_fixture_image_is_a_sized_row_that_opens() {
    let b: Thread = parse("thread_b");
    let lines = turn_lines(&b.turns[0], "Mock B", false);
    let image = lines
        .iter()
        .find(|l| l.tone == Tone::Image)
        .expect("an image row");
    assert_eq!(image.text, "[image] board.png 24x16");
    let url = b.turns[0].files[0].url.clone();
    assert_eq!(image.target, Some(Target::Image(url.clone())));
    assert_eq!(image.link, Some(url));
}

#[test]
fn the_fixture_lists_by_project_and_by_parent() {
    let list: ThreadList = parse("threads");
    let show = |rows: Vec<ListRow>| -> Vec<String> {
        rows.into_iter()
            .map(|r| match r {
                ListRow::Header(p) => format!("# {p}"),
                ListRow::Thread { depth, thread } => {
                    format!("{}{}", "  ".repeat(depth), thread.name)
                }
            })
            .collect()
    };
    // #12670: a branch takes its parent's name (#12616), so the child reads "Weekly schedule check".
    assert_eq!(
        show(list_rows(&list.threads, ListTab::Projects)),
        [
            "# notes",
            "Open board cards",
            "Weekly schedule check",
            "# Unsorted",
            "Weekly schedule check",
        ]
    );
    assert_eq!(
        show(list_rows(&list.threads, ListTab::Threads)),
        [
            "Open board cards",
            "Weekly schedule check",
            "  Weekly schedule check"
        ]
    );
}

#[test]
fn stream_events_parse_from_the_fixture() {
    let events = stream("stream_a");
    assert!(matches!(events.last(), Some(StreamEvent::Done)));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, StreamEvent::File(f) if f.name == "weekly-plan.md"))
    );
    assert!(
        stream("stream_b")
            .iter()
            .any(|e| matches!(e, StreamEvent::File(f) if f.width == Some(24)))
    );
}

#[test]
fn the_fixture_stream_replays_through_the_app() {
    let mut app = App::default();
    app.apply(Msg::Assistants(parse("assistants")));
    let started: TurnStarted = parse("turn_started");
    app.apply(Msg::Opened(Thread {
        id: started.thread.id.clone(),
        assistant: started.thread.assistant.clone(),
        ..Thread::default()
    }));
    for c in "What is on this week?".chars() {
        app.key(trusty_assistants::tui::app::Key::Char(c));
    }
    app.key(trusty_assistants::tui::app::Key::Enter);
    let effects = app.apply(Msg::Started {
        started: started.clone(),
        text: "What is on this week?".into(),
    });
    assert!(matches!(effects.as_slice(), [Effect::Stream { .. }]));
    // #14797: a root file only suggests a project, so the new thread starts Unsorted.
    assert!(
        app.project_line()
            .starts_with("project: Unsorted (no folder or default)")
    );
    let mut last = Vec::new();
    for ev in stream("stream_a") {
        last = app.apply(Msg::Stream(ev));
        if app.live.is_some() {
            let live = app.live.as_ref().map(|l| l.as_turn()).expect("live turn");
            assert!(!live.result.unwrap_or_default().contains("thread-name"));
        }
    }
    let t = app.thread.as_ref().expect("thread");
    assert_eq!(t.name, "Weekly schedule check"); // from the thread event
    assert_eq!(
        last,
        [Effect::Open {
            assistant: started.thread.assistant.clone(),
            id: started.thread.id.clone()
        }]
    );
    app.apply(Msg::Opened(parse("thread_a")));
    assert!(app.transcript().iter().any(|l| l.text == "▸ Worked for 1s"));
}
