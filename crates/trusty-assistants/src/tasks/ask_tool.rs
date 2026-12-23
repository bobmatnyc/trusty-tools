//! `task_lists`: the read-only ask tool over the native task lists (#13437).
//!
//! Why: an assistant should answer "what's on my work list?" from its own
//! store, in plain words, without seeing a list the person it is talking to
//! may not see, and without a write path in this slice.
//! What: [`TaskListsTool`] reads the store unlocked as one viewer, fixed when
//! the registry is built ([`viewer_for`]): the owner, on the owner channel
//! only. Every other turn gets [`OWNER_ONLY`] before any read. A steering key
//! (`user`, `principal`, `owner`, `as`) is refused before any read. `lists` names each visible
//! list with its open count; `tasks` names one list's tasks. A missing or
//! forbidden list reads [`NOT_FOUND`]. Ids appear only under `id_hint`, and
//! only when `show_ids` is true. The result is fenced like any outside read
//! (it is not in `UNFENCED_TOOLS`).
//! Test: `crate::ask::tests::task_lists_tests` — the whole module.

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate};
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolResult};

use super::fold::{Task, TaskFold, TaskList};
use super::principal::Principal;
use super::record::TaskStatus;
use super::store::TaskStore;
use crate::ask::{AskOrigin, Origin};
use crate::assistants::AssistantHome;

/// The tool's registered name.
pub const TASK_LISTS_TOOL_NAME: &str = "task_lists";

/// The answer for a list that is missing or that the viewer may not see.
pub const NOT_FOUND: &str = "I can't find a list called that.";

/// The refusal on any turn that is not the owner's own channel.
pub const OWNER_ONLY: &str = "I can read the task lists only when the owner asks me directly.";

/// Arguments that would pick whose lists are read; the viewer is fixed.
pub const STEERING_KEYS: &[&str] = &["user", "principal", "owner", "as"];

/// Tasks or lists returned when the model does not ask for a number.
const DEFAULT_MAX_RESULTS: usize = 20;

/// Hard cap on returned tasks or lists.
const MAX_RESULTS: usize = 50;

/// The principal a turn reads as, or `None` when the turn may read nothing.
///
/// Why: the owner is the only human ask viewer in this slice, and only the
/// owner channel is known to be the owner. Reading as the assistant on any
/// other turn would hand its private lists, and every list shared with or
/// targeted at it, to a caller who is not the owner.
/// What: [`Principal::owner`] when [`AskOrigin::is_owner_channel`] holds and
/// the thread is not an event thread; `None` for every other origin,
/// `Plan` and a missing origin included.
/// Test: `crate::ask::tests::task_lists_tests::a_non_owner_ask_is_refused_before_any_read`,
/// `crate::ask::tests::task_lists_tests::a_list_shared_with_the_assistant_stays_unread_off_the_owner_channel`.
pub fn viewer_for(origin: Option<AskOrigin>, thread: Option<Origin>) -> Option<Principal> {
    // #13437: fail closed; a non-owner turn never reads as the assistant.
    (AskOrigin::is_owner_channel(origin) && thread != Some(Origin::Event)).then(Principal::owner)
}

/// The read-only task list tool for one assistant and one viewer.
/// Test: `crate::ask::tests::task_lists_tests` — the whole module.
pub struct TaskListsTool {
    store: TaskStore,
    viewer: Option<Principal>,
}

impl TaskListsTool {
    /// A tool over `home`'s store, reading as `viewer`; `None` refuses every
    /// call with [`OWNER_ONLY`]. Touches no filesystem.
    pub fn new(home: &AssistantHome, viewer: Option<Principal>) -> Self {
        Self {
            store: TaskStore::for_home(home),
            viewer,
        }
    }
}

/// One parsed call.
struct Request {
    list: Option<String>,
    state: Option<TaskStatus>,
    assignee: Option<Principal>,
    limit: usize,
    show_ids: bool,
}

#[async_trait]
impl ToolExecutor for TaskListsTool {
    fn name(&self) -> &str {
        TASK_LISTS_TOOL_NAME
    }

    fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": TASK_LISTS_TOOL_NAME,
                "description": "Read the owner's task lists (theirs, and the ones shared \
                                with them). Works only when the owner asks you directly; \
                                any other conversation is refused. `lists` names each \
                                list with how many tasks are open; `tasks` reads one list. \
                                Read-only. Answer in plain words; mention an id only when \
                                the person asks for it (then pass show_ids).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["lists", "tasks"] },
                        "list": { "type": "string", "description": "The list's name, for `tasks`." },
                        "state": {
                            "type": "string",
                            "enum": ["open", "in_progress", "blocked", "done", "cancelled"],
                            "description": "Only tasks in this state (default: every task not done or cancelled)."
                        },
                        "assignee": { "type": "string", "enum": ["me", "assistant"] },
                        "max_results": { "type": "integer", "description": "At most 50 (default 20)." },
                        "show_ids": { "type": "boolean", "description": "Add ids, only when asked for them." }
                    },
                    "required": ["action"]
                }
            }
        })
    }

    async fn execute(&self, args: Value) -> ToolResult {
        // #13437: a turn off the owner channel is refused before any read.
        let Some(viewer) = self.viewer.as_ref() else {
            return ToolResult::err(OWNER_ONLY);
        };
        let request = match self.parse(viewer, &args) {
            Ok(request) => request,
            Err(message) => return ToolResult::err(message),
        };
        let store = self.store.clone();
        let read = tokio::task::spawn_blocking(move || store.fold().map_err(|e| e.to_string()))
            .await
            .map_err(|e| e.to_string())
            .and_then(|fold| fold);
        let fold = match read {
            Ok(fold) => fold,
            Err(e) => return ToolResult::err(format!("I couldn't read the task lists: {e}")),
        };
        ToolResult::ok(match request.list.as_deref() {
            None => lists_text(&fold, viewer, &request),
            Some(name) => match fold.resolve_list(viewer, name) {
                Ok(list) => tasks_text(&fold, list, &request),
                Err(_) => NOT_FOUND.to_string(),
            },
        })
    }
}

impl TaskListsTool {
    /// Validate `args` before any read; the error text goes to the model.
    fn parse(&self, viewer: &Principal, args: &Value) -> Result<Request, String> {
        if let Some(key) = STEERING_KEYS.iter().find(|k| args.get(**k).is_some()) {
            return Err(format!(
                "`{key}` is not an argument: this tool reads only the lists of the \
                 person you are talking to"
            ));
        }
        let list = match text(args, "action") {
            Some("lists") => None,
            Some("tasks") => match text(args, "list") {
                Some(name) if !name.is_empty() => Some(name.to_string()),
                _ => return Err("`tasks` needs the `list` name".to_string()),
            },
            _ => return Err("`action` is `lists` or `tasks`; there is no other action".to_string()),
        };
        let state = text(args, "state")
            .map(|s| TaskStatus::parse(s).map_err(|e| e.to_string()))
            .transpose()?;
        let assignee = match text(args, "assignee") {
            None => None,
            Some("assistant") => Some(self.store.assistant()),
            Some("me") if *viewer == Principal::owner() => Some(Principal::owner()),
            Some("me") => {
                return Err(
                    "I don't know who you are in this conversation, so I can't filter by you"
                        .to_string(),
                );
            }
            Some(other) => return Err(format!("`assignee` is `me` or `assistant`, not `{other}`")),
        };
        let limit =
            args.get("max_results")
                .and_then(Value::as_u64)
                .map_or(DEFAULT_MAX_RESULTS, |n| {
                    usize::try_from(n)
                        .unwrap_or(MAX_RESULTS)
                        .clamp(1, MAX_RESULTS)
                });
        let show_ids = args
            .get("show_ids")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        Ok(Request {
            list,
            state,
            assignee,
            limit,
            show_ids,
        })
    }
}

/// The trimmed string argument `key`, if any.
fn text<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str).map(str::trim)
}

/// `Work: 3 open.` per visible list, at most `limit` of them.
fn lists_text(fold: &TaskFold, viewer: &Principal, request: &Request) -> String {
    let lists = fold.visible_lists(viewer);
    if lists.is_empty() {
        return "There are no task lists yet.".to_string();
    }
    let mut lines: Vec<String> = lists
        .iter()
        .take(request.limit)
        .map(|list| {
            let open = fold
                .tasks_in(&list.id)
                .iter()
                .filter(|t| t.state.is_live())
                .count();
            format!("{}: {open} open.", list.name)
        })
        .collect();
    if lists.len() > request.limit {
        lines.push(format!("And {} more.", lists.len() - request.limit));
    }
    if request.show_ids {
        let hints: Vec<String> = lists
            .iter()
            .take(request.limit)
            .map(|l| format!("{} = {}", l.name, l.id))
            .collect();
        lines.push(format!("id_hint: {}", hints.join("; ")));
    }
    lines.join("\n")
}

/// `Work: 3 open. Draft the Q1 note, due Dec 14; …` for one list.
///
/// What: tasks with a due date come first, soonest first; then the undated
/// ones. Within a group the order is [`TaskFold::tasks_in`]'s creation order
/// (the sort is stable). `limit` cuts after this order.
/// Test: `crate::ask::tests::task_lists_tests::open_tasks_read_soonest_due_first_then_in_creation_order`.
fn tasks_text(fold: &TaskFold, list: &TaskList, request: &Request) -> String {
    let all = fold.tasks_in(&list.id);
    let open = all.iter().filter(|t| t.state.is_live()).count();
    let mut shown: Vec<&Task> = all
        .into_iter()
        .filter(|t| match request.state {
            Some(state) => t.state == state,
            None => t.state.is_live(),
        })
        .filter(|t| request.assignee.is_none() || t.assignee == request.assignee)
        .collect();
    // #13437: dated before undated (`false < true`), then the soonest date.
    shown.sort_by_key(|t| {
        let due = t.due.as_deref().and_then(due_date);
        (due.is_none(), due)
    });
    let mut text = format!("{}: {open} open.", list.name);
    if shown.is_empty() {
        text.push_str(" Nothing matches.");
        return text;
    }
    let phrases: Vec<String> = shown
        .iter()
        .take(request.limit)
        .copied()
        .map(phrase)
        .collect();
    text.push(' ');
    text.push_str(&phrases.join("; "));
    text.push('.');
    if shown.len() > request.limit {
        text.push_str(&format!(" And {} more.", shown.len() - request.limit));
    }
    if request.show_ids {
        let hints: Vec<String> = shown
            .iter()
            .take(request.limit)
            .map(|t| format!("{} = {}", t.title, t.id))
            .collect();
        text.push_str(&format!("\nid_hint: {}", hints.join("; ")));
    }
    text
}

/// One task in plain words: title, then any state other than open, due date
/// and assignee.
fn phrase(task: &Task) -> String {
    let mut parts = vec![task.title.clone()];
    match task.state {
        TaskStatus::Open => {}
        TaskStatus::InProgress => parts.push("in progress".to_string()),
        other => parts.push(other.as_str().to_string()),
    }
    if let Some(due) = task.due.as_deref() {
        parts.push(format!("due {}", spoken_date(due)));
    }
    match &task.assignee {
        None => {}
        Some(Principal::Assistant(_)) => parts.push("assigned to the assistant".to_string()),
        Some(Principal::User(id)) => parts.push(format!("assigned to {id}")),
    }
    parts.join(", ")
}

/// `2026-12-14` as `Dec 14`; any other text as given.
fn spoken_date(due: &str) -> String {
    due_date(due).map_or_else(|| due.to_string(), |d| d.format("%b %-d").to_string())
}

/// The calendar date of a stored due value: `YYYY-MM-DD`, or the date of an
/// RFC 3339 time in its own offset.
fn due_date(due: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(due, "%Y-%m-%d").ok().or_else(|| {
        DateTime::parse_from_rfc3339(due)
            .ok()
            .map(|t| t.date_naive())
    })
}
