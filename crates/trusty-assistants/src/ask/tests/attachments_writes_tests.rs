//! No write without an approval step on a turn with files (#14330).
//!
//! Test: this module IS the test surface.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::attachments_input_tests::{SESSION, png, upload};
use super::memory_write_tests::{home, rows};
use super::{Scripted, empty_servers, instance, text, tool_call};
use crate::ask::attachments_input::Attached;
use crate::ask::attachments_writes::{WITHHELD, with_notice, withheld};
use crate::ask::memory_write::TEST_SOCKET;
use crate::ask::{AskEngine, AskOrigin, FilesSession, SAVE_MARKDOWN_TOOL_NAME, TurnLog};
use crate::assistants::AssistantHome;
use crate::tools::assistant_memory::m47_tests::{Drawers, slot_daemon};

const REPLY: &str = "Here is what I can say.";
const SLOT: &str = "person:daughter/name";

/// One owner ask whose model makes each of `calls`, then replies [`REPLY`],
/// with the upload `file`, if any; the answer.
async fn ask(
    tmp: &tempfile::TempDir,
    home: &AssistantHome,
    socket: &Path,
    calls: &[(&str, Value)],
    file: Option<(&str, &[u8])>,
) -> String {
    let names = file.map(|(name, data)| upload(home, name, data));
    let mut script: Vec<_> = calls
        .iter()
        .map(|(name, args)| tool_call(name, args.clone()))
        .collect();
    script.push(text(REPLY));
    let engine = AskEngine::new(home.clone(), Arc::new(Scripted::new(script)))
        .with_mcp_config(empty_servers(tmp))
        .with_origin(Some(AskOrigin::Cli))
        .with_files_session(Some(FilesSession::parse(SESSION).expect("session")))
        .with_attachments(names.into_iter().collect());
    TEST_SOCKET
        .scope(socket.to_path_buf(), engine.ask("What does this say?"))
        .await
        .expect("the ask answers")
}

/// Why: an image turn and a text turn both save, correct and forget nothing,
/// and the user is told so once. The same calls run on a turn without files.
#[tokio::test]
async fn a_turn_with_a_file_changes_no_memory() {
    let image = png();
    let files: [(&str, &[u8]); 2] = [
        ("a.png", image.as_slice()),
        ("a.txt", b"Daughter is Eve.".as_slice()),
    ];
    for file in files {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = home(&tmp, "home-a");
        let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
        let daemon = slot_daemon(drawers.clone()).await;
        let remember = |value: &str| {
            (
                "memory_remember",
                json!({ "text": value, "fact_key": SLOT }),
            )
        };
        ask(&tmp, &home, daemon.socket(), &[remember("Ann")], None).await;
        let before = rows(&drawers);
        assert_eq!(before.len(), 1, "{before:?}");
        let id = drawers.lock().expect("lock")[0].1.clone();

        let calls = [
            ("memory_remember", json!({ "text": "Eve likes tea" })),
            remember("Eve"),
            ("memory_forget", json!({ "drawer_id": id })),
        ];
        let answer = ask(&tmp, &home, daemon.socket(), &calls, Some(file)).await;
        assert_eq!(rows(&drawers), before, "{file:?}");
        assert_eq!(answer, format!("{REPLY}\n\n{WITHHELD}"));
        // The turn is logged: a withheld write is no failed call.
        assert_eq!(TurnLog::for_home(&home).read().expect("log").len(), 2);

        ask(&tmp, &home, daemon.socket(), &calls[..2], None).await;
        assert_eq!(rows(&drawers).len(), 2, "a turn without files still writes");
    }
}

/// Why: `save_markdown` writes the conversation's own files with no approval.
#[tokio::test]
async fn a_turn_with_a_file_saves_no_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let saved = home.attachments_dir().join(SESSION).join("note.md");
    let calls = [(
        SAVE_MARKDOWN_TOOL_NAME,
        json!({ "content": "Some new text.", "title": "Note" }),
    )];
    let file: Option<(&str, &[u8])> = Some(("a.txt", b"hello".as_slice()));
    let answer = ask(&tmp, &home, tmp.path(), &calls, file).await;
    assert!(!saved.exists());
    assert!(answer.ends_with(WITHHELD), "{answer}");
    let answer = ask(&tmp, &home, tmp.path(), &calls, None).await;
    assert!(saved.exists());
    assert!(!answer.contains(WITHHELD), "{answer}");
}

/// A tool that records each call it runs.
struct Counting {
    name: &'static str,
    ran: Arc<Mutex<Vec<Value>>>,
}

#[async_trait]
impl ToolExecutor for Counting {
    fn name(&self) -> &str {
        self.name
    }

    fn schema(&self) -> Value {
        json!({ "type": "function", "function": {
            "name": self.name, "description": "fixture", "parameters": { "type": "object" } } })
    }

    async fn execute(&self, args: Value) -> ToolResult {
        self.ran.lock().expect("lock").push(args);
        ToolResult::ok("ran")
    }
}

fn no_content() -> Arc<Attached> {
    Arc::new(Attached {
        images: Vec::new(),
        block: String::new(),
        text: String::new(),
        notes: Vec::new(),
        delivered: AtomicBool::new(true),
        withheld: AtomicBool::new(false),
    })
}

/// Dispatch `tool` with `args` on a turn with files; whether it ran, and
/// whether the notice is due.
async fn run(home: &AssistantHome, tool: &'static str, args: Value) -> (bool, bool) {
    let ran = Arc::new(Mutex::new(Vec::new()));
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(Counting {
        name: tool,
        ran: Arc::clone(&ran),
    }));
    let attached = no_content();
    let registry = withheld(registry, home, Some(&attached));
    let result = registry.dispatch(tool, args).await;
    let ran = !ran.lock().expect("lock").is_empty();
    assert_eq!(ran, !result.is_error(), "{}", result.content());
    (ran, attached.withheld.load(Ordering::SeqCst))
}

/// Every write that runs without an approval step is refused; a read, a
/// proposal and a call the owner approves pass to their tool.
#[tokio::test]
async fn each_write_without_an_approval_step_is_named() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    for (tool, args) in [
        ("memory_remember", json!({ "text": "x" })),
        ("memory_forget", json!({ "drawer_id": "d" })),
        (
            "memory_forget",
            json!({ "drawer_ids": ["d"], "approval_id": null }),
        ),
        ("save_markdown", json!({ "content": "x" })),
        (
            "save_markdown",
            json!({ "content": "x", "replace": "a.md" }),
        ),
        ("own_tasks", json!({ "action": "create", "title": "x" })),
        ("own_tasks", json!({ "action": "update", "task_id": "t" })),
        ("own_tasks", json!({ "action": "complete", "task_id": "t" })),
        ("own_calendar", json!({ "action": "create" })),
        ("own_calendar", json!({ "action": "update" })),
        ("gmail_draft", json!({ "subject": "x" })),
        ("drive_create", json!({ "name": "x" })),
        // #14492: a file's content does not become a message.
        ("message_architect", json!({ "text": "x" })),
    ] {
        let got = run(&home, tool, args.clone()).await;
        assert_eq!(got, (false, true), "{tool} {args}");
    }
    for (tool, args) in [
        ("okg_search", json!({ "query": "x" })),
        ("memory_list", json!({})),
        ("own_tasks", json!({ "action": "list" })),
        ("own_calendar", json!({ "action": "list" })),
        ("workspace_edit", json!({ "action": "read_doc" })),
        ("own_tasks", json!({ "action": "delete", "task_id": "t" })),
        ("send_email", json!({ "subject": "x" })),
        ("propose_handoff", json!({ "task": "x" })),
        ("architect_requests", json!({})),
        (
            "memory_forget",
            json!({ "drawer_ids": ["d"], "approval_id": "wa-1" }),
        ),
        (
            "save_markdown",
            json!({ "content": "x", "category": "briefs" }),
        ),
    ] {
        let got = run(&home, tool, args.clone()).await;
        assert_eq!(got, (true, false), "{tool} {args}");
    }
}

/// Why: the owner can set any action to `free`; the class is read per call.
#[tokio::test]
async fn a_turn_with_a_file_runs_no_free_write() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let seeded = std::fs::read_to_string(home.config_path()).unwrap_or_default();
    std::fs::write(
        home.config_path(),
        format!("{seeded}\n[write_classes]\n\"own_tasks.delete\" = \"free\"\n"),
    )
    .expect("write config.toml");
    let args = json!({ "action": "delete", "task_id": "t" });
    assert_eq!(run(&home, "own_tasks", args).await, (false, true));
}

/// The notice goes before the line that names the thread, and only when due.
#[test]
fn the_notice_is_shown_once_and_only_when_due() {
    let attached = no_content();
    let answer = "Read.\n\nthread-name: Notes".to_string();
    assert_eq!(with_notice(answer.clone(), Some(&attached)), answer);
    assert_eq!(with_notice(answer.clone(), None), answer);
    attached.withheld.store(true, Ordering::SeqCst);
    assert_eq!(
        with_notice(answer, Some(&attached)),
        format!("Read.\n\n{WITHHELD}\n\nthread-name: Notes")
    );
}
