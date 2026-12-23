//! Tests of `ta tui`'s screens and keys, with no terminal and no server (#12453 I6).

use super::*;
use crate::tui::model::{AssistantInfo, ProducedFile, ThreadEvent};

fn summary(
    id: &str,
    assistant: &str,
    project: &str,
    parent: Option<&str>,
    updated: f64,
) -> ThreadSummary {
    ThreadSummary {
        id: id.into(),
        assistant: assistant.into(),
        name: format!("name {id}"),
        project: project.into(),
        project_source: "unsorted".into(),
        parent: parent.map(str::to_string),
        updated,
    }
}

fn app_with_threads() -> App {
    let mut app = App::default();
    app.apply(Msg::Assistants(AssistantList {
        default: "a".into(),
        assistants: vec![
            AssistantInfo {
                id: "a".into(),
                name: "Alpha".into(),
            },
            AssistantInfo {
                id: "b".into(),
                name: "Beta".into(),
            },
        ],
    }));
    app.apply(Msg::Threads(ThreadList {
        threads: vec![
            summary("t2", "b", "P2", None, 2.0),
            summary("t1", "a", "P1", None, 1.0),
        ],
        assistants: vec!["a".into(), "b".into()],
    }));
    app
}

fn open(app: &mut App, id: &str, assistant: &str) {
    app.apply(Msg::Opened(Thread {
        id: id.into(),
        assistant: assistant.into(),
        name: "Old name".into(),
        project: "Unsorted".into(),
        project_source: "unsorted".into(),
        ..Thread::default()
    }));
}

#[test]
fn the_threads_view_toggles_filters_and_opens() {
    let mut app = app_with_threads();
    assert_eq!(
        app.start(),
        [Effect::LoadAssistants, Effect::LoadThreads(None)]
    );
    assert_eq!(app.screen, Screen::Threads);
    assert!(matches!(app.rows()[0], ListRow::Header(ref p) if p == "P2"));
    app.key(Key::Tab);
    assert_eq!(app.tab, ListTab::Threads);
    assert_eq!(
        app.key(Key::Char('f')),
        [Effect::LoadThreads(Some("a".into()))]
    );
    assert_eq!(
        app.key(Key::Char('f')),
        [Effect::LoadThreads(Some("b".into()))]
    );
    assert_eq!(app.key(Key::Char('f')), [Effect::LoadThreads(None)]);
    app.key(Key::Down);
    assert_eq!(
        app.key(Key::Enter),
        [Effect::Open {
            assistant: "a".into(),
            id: "t1".into()
        }]
    );
}

#[test]
fn new_thread_asks_no_project_and_opens_the_thread() {
    let mut app = app_with_threads();
    assert_eq!(app.key(Key::Char('n')), [Effect::NewThread("a".into())]);
    let created = summary("t3", "a", "Unsorted", None, 3.0);
    assert_eq!(
        app.apply(Msg::Created(created)),
        [Effect::Open {
            assistant: "a".into(),
            id: "t3".into()
        }]
    );
    open(&mut app, "t3", "a");
    assert_eq!(app.screen, Screen::Thread);
    assert_eq!(app.focus, Focus::Input);
}

#[test]
fn a_sent_message_streams_folds_its_work_and_renames_the_thread() {
    let mut app = app_with_threads();
    open(&mut app, "t1", "a");
    for c in "hello".chars() {
        app.key(Key::Char(c));
    }
    assert_eq!(
        app.key(Key::Enter),
        [Effect::Send {
            assistant: "a".into(),
            thread: Some("t1".into()),
            text: "hello".into()
        }]
    );
    let started = TurnStarted {
        turn_id: "turn_1".into(),
        thread: summary("t1", "a", "Unsorted", None, 4.0),
    };
    assert_eq!(
        app.apply(Msg::Started {
            started,
            text: "hello".into()
        }),
        [Effect::Stream {
            assistant: "a".into(),
            turn_id: "turn_1".into()
        }]
    );
    for ev in [
        StreamEvent::Chunk("Looking. ".into()),
        StreamEvent::Tool { running: true },
        StreamEvent::Tool { running: false },
        StreamEvent::File(ProducedFile {
            name: "plan.md".into(),
            kind: "text".into(),
            url: "/api/f".into(),
            ..ProducedFile::default()
        }),
        StreamEvent::Chunk("Done.".into()),
        StreamEvent::Thread(ThreadEvent {
            id: "t1".into(),
            name: "New name".into(),
            project: "P1".into(),
            project_source: "root".into(),
        }),
    ] {
        assert!(app.apply(Msg::Stream(ev)).is_empty());
    }
    let live = app.live.as_ref().expect("streaming").as_turn();
    assert_eq!(
        live.work
            .iter()
            .map(|s| s.kind.as_str())
            .collect::<Vec<_>>(),
        ["text", "tool"]
    );
    assert_eq!(live.result.as_deref(), Some("Done."));
    let t = app.thread.as_ref().expect("thread");
    assert_eq!((t.name.as_str(), t.project.as_str()), ("New name", "P1"));
    assert!(
        app.items
            .iter()
            .any(|i| i.id == "t1" && i.name == "New name")
    );
    assert!(app.transcript().iter().any(|l| l.text == "▸ Working…"));
    // done: the saved thread is read again, and only it stays on screen
    assert_eq!(
        app.apply(Msg::Stream(StreamEvent::Done)),
        [Effect::Open {
            assistant: "a".into(),
            id: "t1".into()
        }]
    );
    assert!(app.live.is_none());
}

#[test]
fn a_fold_opens_on_enter_and_an_image_opens_in_the_viewer() {
    let mut app = app_with_threads();
    let turn = Turn {
        turn_id: "turn_1".into(),
        text: "board".into(),
        state: "done".into(),
        worked_ms: Some(2000.0),
        files: vec![ProducedFile {
            name: "board.png".into(),
            kind: "image".into(),
            url: "/api/assistants/b/threads/t2/files/board.png".into(),
            width: Some(24),
            height: Some(16),
            ..ProducedFile::default()
        }],
        ..Turn::default()
    };
    app.apply(Msg::Opened(Thread {
        id: "t2".into(),
        assistant: "b".into(),
        turns: vec![turn],
        ..Thread::default()
    }));
    assert!(app.transcript().iter().any(|l| l.text == "▸ Worked for 2s"));
    app.key(Key::Tab);
    app.key(Key::Enter);
    assert!(app.transcript().iter().any(|l| l.text == "▾ Worked for 2s"));
    app.key(Key::Down);
    assert_eq!(
        app.key(Key::Char('o')),
        [Effect::View(
            "/api/assistants/b/threads/t2/files/board.png".into()
        )]
    );
}

#[test]
fn the_project_is_reselected_from_the_list() {
    let mut app = app_with_threads();
    open(&mut app, "t1", "a");
    assert!(
        app.project_line()
            .starts_with("project: Unsorted (no folder or default)")
    );
    assert_eq!(app.key(Key::Ctrl('p')), [Effect::LoadProjects("a".into())]);
    app.apply(Msg::Projects(vec!["notes".into(), "Unsorted".into()]));
    assert_eq!((app.screen, app.project_sel), (Screen::Picker, 1));
    app.key(Key::Up);
    assert_eq!(
        app.key(Key::Enter),
        [Effect::SetProject {
            assistant: "a".into(),
            id: "t1".into(),
            project: "notes".into()
        }]
    );
    let mut moved = summary("t1", "a", "notes", None, 5.0);
    moved.project_source = "manual".into();
    moved.name = "Old name".into();
    app.apply(Msg::ProjectSet(moved));
    assert!(
        app.project_line()
            .starts_with("project: notes (chosen by you)")
    );
}

#[test]
fn a_failed_send_clears_the_pending_turn() {
    let mut app = app_with_threads();
    open(&mut app, "t1", "a");
    app.key(Key::Char('x'));
    app.key(Key::Enter);
    assert!(app.live.is_some());
    app.apply(Msg::Failed("/api/chat/turn answered 400".into()));
    assert!(app.live.is_none());
    assert!(app.status.contains("400"));
}

/// An open thread with `hello` sent; with `turn`, the server started it.
fn sent(turn: Option<&str>) -> App {
    let mut app = app_with_threads();
    open(&mut app, "t1", "a");
    for c in "hello".chars() {
        app.key(Key::Char(c));
    }
    app.key(Key::Enter);
    if let Some(id) = turn {
        let started = TurnStarted {
            turn_id: id.into(),
            thread: summary("t1", "a", "Unsorted", None, 4.0),
        };
        app.apply(Msg::Started {
            started,
            text: "hello".into(),
        });
    }
    app
}

// #12453 I7: Ctrl-C cancels a running turn and the UI stays open.
#[test]
fn ctrl_c_cancels_a_running_turn_and_keeps_the_ui_open() {
    let mut app = sent(Some("turn_1"));
    app.apply(Msg::Stream(StreamEvent::Chunk("partial".into())));
    assert_eq!(app.key(Key::Ctrl('c')), [cancel("turn_1")]);
    assert!(!app.quit, "a cancel is not a quit");
    assert!(app.live.is_none(), "no turn runs after the cancel");
    assert_eq!(app.screen, Screen::Thread);
    let shown: Vec<String> = app.transcript().into_iter().map(|l| l.text).collect();
    assert!(shown.iter().any(|l| l == "partial"), "{shown:#?}");
    // The daemon stops at its next turn boundary, so the model step running
    // at Ctrl-C still finishes; the note claims no more than that.
    let note = "cancelled — stops after the current model step";
    assert!(shown.iter().any(|l| l == note), "{shown:#?}");
    assert!(app.status.starts_with(note), "{}", app.status);
    // a stream event already in flight changes nothing
    assert!(app.apply(Msg::Stream(StreamEvent::Done)).is_empty());
    assert_eq!(
        app.transcript()
            .into_iter()
            .map(|l| l.text)
            .collect::<Vec<_>>(),
        shown
    );
}

// #12453 I7: a second Ctrl-C right after the cancel quits; with no turn it quits at once.
#[test]
fn a_second_ctrl_c_after_a_cancel_quits() {
    let mut app = sent(Some("turn_1"));
    app.key(Key::Ctrl('c'));
    assert!(!app.quit);
    assert!(app.key(Key::Ctrl('c')).is_empty());
    assert!(app.quit, "the second Ctrl-C quits");
    let mut idle = app_with_threads();
    idle.key(Key::Ctrl('c'));
    assert!(idle.quit, "with no turn running, Ctrl-C quits");
}

fn cancel(turn_id: &str) -> Effect {
    Effect::Cancel {
        assistant: "a".into(),
        turn_id: turn_id.into(),
    }
}

// #12453 I7: once the server answers the cancel, the thread is read again,
// so the screen shows the turn as the server saved it, not the local guess.
#[test]
fn after_a_cancel_the_thread_is_read_again() {
    let mut app = sent(Some("turn_1"));
    assert_eq!(app.key(Key::Ctrl('c')), [cancel("turn_1")]);
    let reread = Effect::Open {
        assistant: "a".into(),
        id: "t1".into(),
    };
    assert_eq!(
        app.apply(Msg::Cancelled(None)),
        std::slice::from_ref(&reread)
    );
    // a failed cancel is reported and the thread is still read again
    assert_eq!(app.apply(Msg::Cancelled(Some("no route".into()))), [reread]);
    assert!(app.status.contains("no route"), "{}", app.status);
}

/// The thread `t1` as the server reads it back, its `turn_1` still `open`.
fn reread_open() -> Msg {
    Msg::Opened(Thread {
        id: "t1".into(),
        assistant: "a".into(),
        turns: vec![Turn {
            turn_id: "turn_1".into(),
            text: "hello".into(),
            state: "open".into(),
            ..Turn::default()
        }],
        ..Thread::default()
    })
}

fn turn_1_state(app: &App) -> Option<String> {
    let t = app.thread.as_ref()?;
    t.turns
        .iter()
        .find(|t| t.turn_id == "turn_1")
        .map(|t| t.state.clone())
}

// #12453 I7: a failed cancel leaves the ask running, so the turn is not shown
// cancelled, the failure outlives the re-read, and Ctrl-C warns before it quits.
#[test]
fn a_failed_cancel_keeps_the_turn_open_and_its_status_after_the_reread() {
    let mut app = sent(Some("turn_1"));
    app.key(Key::Ctrl('c'));
    app.apply(Msg::Cancelled(Some("no route".into())));
    assert_ne!(turn_1_state(&app).as_deref(), Some("cancelled"));
    app.apply(reread_open());
    assert!(
        app.status.contains("cancel failed: no route"),
        "{}",
        app.status
    );
    assert_ne!(turn_1_state(&app).as_deref(), Some("cancelled"));
    app.key(Key::Ctrl('c'));
    assert!(!app.quit, "the ask still runs: warn first");
    assert!(app.status.contains("still runs"), "{}", app.status);
    app.key(Key::Ctrl('c'));
    assert!(app.quit, "a Ctrl-C after the warning quits");
}

// #12453: a `cancelling` answer is shown over the re-read, and a new turn clears it.
#[test]
fn a_cancel_still_stopping_says_so_after_the_reread() {
    let mut app = sent(Some("turn_1"));
    app.key(Key::Ctrl('c'));
    assert_eq!(
        app.apply(Msg::Cancelling),
        [Effect::Open {
            assistant: "a".into(),
            id: "t1".into(),
        }]
    );
    app.apply(reread_open());
    assert!(app.status.starts_with("still stopping"), "{}", app.status);
    app.key(Key::Char('x'));
    app.key(Key::Enter);
    app.apply(reread_open());
    assert_eq!(app.status, "opened thread");
}

// #12453 I7: a turn cancelled before the server started it is never streamed,
// and the server is told, so its thread keeps no `open` turn.
#[test]
fn ctrl_c_before_the_turn_starts_cancels_it_on_the_server_and_never_streams() {
    let mut app = sent(None);
    assert!(app.live.is_some());
    assert!(app.key(Key::Ctrl('c')).is_empty(), "no stream to stop yet");
    assert!(!app.quit);
    assert!(app.live.is_none());
    let started = TurnStarted {
        turn_id: "turn_1".into(),
        thread: summary("t1", "a", "Unsorted", None, 4.0),
    };
    let effects = app.apply(Msg::Started {
        started,
        text: "hello".into(),
    });
    assert_eq!(
        effects,
        [cancel("turn_1")],
        "cancelled on the server, never streamed"
    );
    assert!(app.live.is_none());
    assert!(app.status.contains("cancelled"), "{}", app.status);
}

/// Every effect a key or stream event can ask of the terminal. The match has no
/// wildcard, so a new effect (an approve or deny) fails to compile here first.
fn decides_a_tool_call(e: &Effect) -> bool {
    match e {
        Effect::LoadAssistants
        | Effect::LoadThreads(_)
        | Effect::Open { .. }
        | Effect::NewThread(_)
        | Effect::Send { .. }
        | Effect::Stream { .. }
        | Effect::LoadProjects(_)
        | Effect::SetProject { .. }
        | Effect::View(_)
        | Effect::Cancel { .. } => false,
    }
}

// #12453 I7: `ta tui` shows no permission prompt: the stream carries no
// approval event and no effect decides a tool call (that is `ta approve`).
// Ctrl-C during a tool step cancels the turn; a second Ctrl-C quits.
#[test]
fn ctrl_c_at_a_tool_step_cancels_and_the_tui_has_no_approve_path() {
    for event in ["permission", "approval", "approve", "tool_approval"] {
        let data = r#"{"tool": "propose_handoff", "key": "k", "state": "pending"}"#;
        assert_eq!(StreamEvent::from_record(event, data), None, "{event}");
    }
    let mut app = sent(Some("turn_1"));
    assert!(
        app.apply(Msg::Stream(StreamEvent::Tool { running: true }))
            .is_empty()
    );
    let effects = app.key(Key::Ctrl('c'));
    assert_eq!(effects, [cancel("turn_1")]);
    assert!(!effects.iter().any(decides_a_tool_call));
    assert!(!app.quit, "a cancel is not a quit");
    assert!(app.live.is_none(), "no turn runs after the cancel");
    assert_eq!(turn_1_state(&app).as_deref(), Some("cancelled"));
    assert!(app.key(Key::Ctrl('c')).is_empty());
    assert!(app.quit, "the second Ctrl-C quits");
}
