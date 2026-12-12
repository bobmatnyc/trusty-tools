//! The read-only `task_lists` ask tool in the production registry (#13437).
//!
//! Why: the tool must be a read (so an event turn keeps it), have no write
//! action, refuse a steering key before it reads, stay fenced, speak plain
//! words, and show the owner's lists only on the owner channel.
//! Test: this file IS the test.

use chrono::Utc;
use serde_json::{Value, json};
use trusty_code::mcp::McpToolSet;
use trusty_code::tools::{ToolRegistry, ToolResult};

use super::{instance, tool_names, unbound};
use crate::ask::about_me::{AboutTurn, is_acting_class, is_read_class, is_write_class};
use crate::ask::tool_fence::{fenced, is_fenced};
use crate::ask::tools::{build_registry_bound, reads_only};
use crate::ask::{AskOrigin, Origin};
use crate::assistants::AssistantHome;
use crate::tasks::ask_tool::{NOT_FOUND, STEERING_KEYS};
use crate::tasks::{
    NewList, NewTask, Principal, ShareLevel, TASK_LISTS_TOOL_NAME, TaskStore, viewer_for,
};
use crate::untrusted::TOOL_RESULT_FENCE;

/// The production registry for a turn from `origin` in a `thread` thread.
fn registry_for(
    home: &AssistantHome,
    origin: Option<AskOrigin>,
    thread: Option<Origin>,
) -> ToolRegistry {
    let turn = AboutTurn {
        origin,
        thread_origin: thread,
        ..AboutTurn::default()
    };
    build_registry_bound(home, &McpToolSet::default(), unbound(), turn, "ta-ask:test").registry
}

/// The success text of one `task_lists` call.
async fn call(registry: &ToolRegistry, args: Value) -> String {
    match registry.dispatch(TASK_LISTS_TOOL_NAME, args).await {
        ToolResult::Success { text, .. } => text,
        ToolResult::Error { message, .. } => panic!("refused: {message}"),
    }
}

/// The error text of one `task_lists` call.
async fn refused(registry: &ToolRegistry, args: Value) -> String {
    match registry.dispatch(TASK_LISTS_TOOL_NAME, args).await {
        ToolResult::Error { message, .. } => message,
        ToolResult::Success { text, .. } => panic!("ran: {text}"),
    }
}

/// Seed `home`'s store: the owner's `Work` list with two tasks, the
/// assistant's private `Ops` list, and a `Garage` list another user owns.
/// Returns the ids of the two `Work` tasks and the `Work` list.
async fn seed(home: &AssistantHome) -> (String, String, String) {
    let store = TaskStore::for_home(home);
    let now = Utc::now();
    let mut ids = Vec::new();
    for (owner, name) in [
        ("user:owner", "Work"),
        ("assistant:izzie", "Ops"),
        ("user:bob", "Garage"),
    ] {
        let owner = Principal::parse(owner).expect("principal");
        let new = NewList {
            name: name.to_string(),
            owner: owner.clone(),
            target: None,
            source: None,
        };
        ids.push(store.create_list(&owner, new, now).await.expect("list").id);
    }
    let owner = Principal::owner();
    let mut tasks = Vec::new();
    for (title, due) in [
        ("Draft the Q1 note", Some("2026-12-14")),
        ("Call the bank", None),
    ] {
        let new = NewTask {
            list: "Work".to_string(),
            title: title.to_string(),
            due: due.map(str::to_string),
            ..NewTask::default()
        };
        tasks.push(store.add_task(&owner, new, now).await.expect("task").id);
    }
    (tasks[0].clone(), tasks[1].clone(), ids[0].clone())
}

#[tokio::test]
async fn the_tool_is_read_class_and_survives_reads_only() {
    assert!(is_read_class(TASK_LISTS_TOOL_NAME));
    assert!(!is_write_class(TASK_LISTS_TOOL_NAME));
    assert!(!is_acting_class(TASK_LISTS_TOOL_NAME));
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    for origin in [Some(AskOrigin::Cli), Some(AskOrigin::Event), None] {
        let registry = registry_for(&home, origin, None);
        assert!(tool_names(&registry).contains(&TASK_LISTS_TOOL_NAME.to_string()));
        let kept = tool_names(&reads_only(&registry));
        assert!(
            kept.contains(&TASK_LISTS_TOOL_NAME.to_string()),
            "{origin:?}: {kept:?}"
        );
    }
}

#[tokio::test]
async fn it_registers_no_write_action() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let registry = registry_for(&home, Some(AskOrigin::Cli), None);
    let schema = registry.schema_for(TASK_LISTS_TOOL_NAME).expect("schema");
    let actions = &schema["function"]["parameters"]["properties"]["action"]["enum"];
    assert_eq!(actions, &json!(["lists", "tasks"]));
    seed(&home).await;
    let before = std::fs::read_to_string(TaskStore::for_home(&home).path()).expect("store");
    for action in ["add", "create", "done", "edit", "share", "delete"] {
        let message = refused(
            &registry,
            json!({ "action": action, "list": "Work", "title": "x" }),
        )
        .await;
        assert!(message.contains("no other action"), "{action}: {message}");
    }
    let after = std::fs::read_to_string(TaskStore::for_home(&home).path()).expect("store");
    assert_eq!(after, before, "no call wrote");
}

#[tokio::test]
async fn steering_keys_are_refused_before_any_read() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    // A store that cannot be read: a read would answer "couldn't read".
    std::fs::create_dir_all(TaskStore::for_home(&home).path()).expect("dir in the way");
    let registry = registry_for(&home, Some(AskOrigin::Cli), None);
    let unreadable = refused(&registry, json!({ "action": "lists" })).await;
    assert!(unreadable.contains("couldn't read"), "{unreadable}");
    for key in STEERING_KEYS {
        let mut args = json!({ "action": "lists" });
        args[*key] = json!("user:bob");
        let message = refused(&registry, args).await;
        assert!(message.contains("is not an argument"), "{key}: {message}");
    }
}

#[tokio::test]
async fn its_result_is_fenced() {
    assert!(is_fenced(TASK_LISTS_TOOL_NAME));
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    seed(&home).await;
    let registry = fenced(registry_for(&home, Some(AskOrigin::Cli), None));
    let out = registry
        .dispatch(TASK_LISTS_TOOL_NAME, json!({ "action": "lists" }))
        .await;
    let shown = out.content();
    assert!(shown.starts_with(&TOOL_RESULT_FENCE.preamble()), "{shown}");
    assert!(shown.ends_with(&TOOL_RESULT_FENCE.close()), "{shown}");
}

#[tokio::test]
async fn its_text_is_plain_and_ids_appear_only_on_request() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let (draft, bank, work) = seed(&home).await;
    let registry = registry_for(&home, Some(AskOrigin::Cli), None);

    let lists = call(&registry, json!({ "action": "lists" })).await;
    assert_eq!(lists, "Work: 2 open.");
    let tasks = call(&registry, json!({ "action": "tasks", "list": "work" })).await;
    assert_eq!(
        tasks,
        "Work: 2 open. Draft the Q1 note, due Dec 14; Call the bank."
    );
    for text in [&lists, &tasks] {
        for word in [
            draft.as_str(),
            bank.as_str(),
            work.as_str(),
            "drawer",
            "queue",
            "id_hint",
            " id",
        ] {
            assert!(!text.contains(word), "`{word}` in {text}");
        }
    }

    let shown = call(
        &registry,
        json!({ "action": "tasks", "list": "Work", "show_ids": true }),
    )
    .await;
    assert!(shown.contains("id_hint:"), "{shown}");
    assert!(shown.contains(&draft) && shown.contains(&bank), "{shown}");
    let shown = call(&registry, json!({ "action": "lists", "show_ids": true })).await;
    assert!(shown.contains(&work), "{shown}");
}

#[tokio::test]
async fn a_chat_origin_ask_never_sees_the_owners_lists() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    seed(&home).await;
    let owner = registry_for(&home, Some(AskOrigin::Cli), None);
    assert_eq!(
        call(&owner, json!({ "action": "lists" })).await,
        "Work: 2 open."
    );

    let others = [
        (Some(AskOrigin::Chat), None),
        (Some(AskOrigin::Event), None),
        (Some(AskOrigin::Unknown), None),
        (Some(AskOrigin::Mcp), None),
        (Some(AskOrigin::Plan), None),
        (None, None),
        (Some(AskOrigin::Cli), Some(Origin::Event)),
    ];
    for (origin, thread) in others {
        assert_eq!(viewer_for(origin, thread, &home), Principal::of_home(&home));
        let registry = registry_for(&home, origin, thread);
        // The assistant's own private list only.
        let lists = call(&registry, json!({ "action": "lists" })).await;
        assert_eq!(lists, "Ops: 0 open.", "{origin:?}/{thread:?}");
        let work = call(&registry, json!({ "action": "tasks", "list": "Work" })).await;
        assert_eq!(work, NOT_FOUND, "{origin:?}/{thread:?}");
    }
}

#[tokio::test]
async fn a_forbidden_list_reads_like_a_missing_one() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    seed(&home).await;
    let registry = registry_for(&home, Some(AskOrigin::Cli), None);
    let garage = call(&registry, json!({ "action": "tasks", "list": "Garage" })).await;
    let nowhere = call(&registry, json!({ "action": "tasks", "list": "Nowhere" })).await;
    let ops = call(&registry, json!({ "action": "tasks", "list": "Ops" })).await;
    assert_eq!(garage, NOT_FOUND);
    assert_eq!(nowhere, NOT_FOUND);
    assert_eq!(ops, NOT_FOUND, "the assistant's private list");

    // Shared to the owner, the assistant's list reads.
    let izzie = Principal::of_home(&home);
    TaskStore::for_home(&home)
        .share(
            &izzie,
            "Ops",
            Principal::owner(),
            ShareLevel::Read,
            Utc::now(),
        )
        .await
        .expect("share");
    let ops = call(&registry, json!({ "action": "tasks", "list": "Ops" })).await;
    assert_eq!(ops, "Ops: 0 open. Nothing matches.");
}

#[tokio::test]
async fn open_tasks_read_soonest_due_first_then_in_creation_order() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let store = TaskStore::for_home(&home);
    let owner = Principal::owner();
    // One timestamp for every record, so only file order can break a tie.
    let now = Utc::now();
    let new = NewList {
        name: "Errands".to_string(),
        owner: owner.clone(),
        target: None,
        source: None,
    };
    store.create_list(&owner, new, now).await.expect("list");
    for (title, due) in [
        ("Pay rent", None),
        ("File taxes", Some("2026-12-20")),
        ("Buy stamps", None),
        ("Renew passport", Some("2026-12-15")),
        ("Water plants", None),
    ] {
        let new = NewTask {
            list: "Errands".to_string(),
            title: title.to_string(),
            due: due.map(str::to_string),
            ..NewTask::default()
        };
        store.add_task(&owner, new, now).await.expect("task");
    }
    let registry = registry_for(&home, Some(AskOrigin::Cli), None);
    let tasks = call(&registry, json!({ "action": "tasks", "list": "Errands" })).await;
    assert_eq!(
        tasks,
        "Errands: 5 open. Renew passport, due Dec 15; File taxes, due Dec 20; \
         Pay rent; Buy stamps; Water plants."
    );
}
