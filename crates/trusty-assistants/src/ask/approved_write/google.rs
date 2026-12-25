//! The Google writes behind the approved-write wrapper: per-call class keys,
//! their default classes, and the bound-account check (#13317).
//!
//! Why: one Google tool runs several kinds of write. Creating a task is
//! routine; deleting one, or a calendar event that invites guests, is not.
//! The class must follow the call's arguments, and the defaults are the
//! owner's runtime config, so they live in this table and never at a call
//! site. Each instance writes only as its own bound Google account.
//! What: [`class_key`] names the row a call is classed by: `own_tasks.<action>`,
//! `own_calendar.<action>` (`<action>_with_guests` when [`carries_guests`]),
//! `workspace_edit.<action>`, or the bare tool name for a one-action tool.
//! [`DEFAULT_CLASSES`] gives each known key its class when `[write_classes]`
//! has no row for it; a key it does not name is refused
//! ([`super::classes::WriteClasses::class_of_call`]). [`bound_account`]
//! refuses, before any dispatch or proposal, a call that names an account or
//! calendar and a call for an instance with no usable bound account.
//! Test: `crate::ask::tests::google_writes_tests` — the whole module.

use crate::ask::tools::gmail_archive::NAME as ARCHIVE;
use serde_json::Value;

use super::classes::WriteClass;
use crate::ask::bound_account::{AccountBinding, forced_account};
use crate::ask::calendar::{CALENDAR_TOOL_NAME, STEERING_KEYS};
use crate::ask::gw_backend::GWORKSPACE_PROVIDER;
use crate::ask::tasks::TASKS_TOOL_NAME;
use crate::ask::tools::google_create::{DRIVE_CREATE_TOOL_NAME, GMAIL_DRAFT_TOOL_NAME};
use crate::ask::workspace_edit::WORKSPACE_EDIT_TOOL_NAME;

/// The Google write tools the ask path registers behind the wrapper.
/// Test: `crate::ask::tests::google_writes_tests::every_google_write_tool_has_default_rows`.
pub const GOOGLE_WRITE_TOOLS: &[&str] = &[
    TASKS_TOOL_NAME,
    CALENDAR_TOOL_NAME,
    ARCHIVE,
    GMAIL_DRAFT_TOOL_NAME,
    DRIVE_CREATE_TOOL_NAME,
    WORKSPACE_EDIT_TOOL_NAME,
];

/// The default class of each Google write key, used when `[write_classes]`
/// has no row for the key. The owner's proposal, pending his confirmation;
/// a row in `config.toml` overrides any of them.
///
/// The rows after `workspace_edit` name writes no tool runs yet (send,
/// share, rename, upload, filters), so their class is set before they ship.
/// Such a row, default or written, is inert: registration reads rows only
/// for [`GOOGLE_WRITE_TOOLS`], and the wrapper wraps only registered tools.
/// Test: `crate::ask::tests::google_writes_tests::the_default_rows_follow_the_owner_proposal`,
/// `crate::ask::tests::google_writes_tests::a_row_with_no_tool_behind_it_is_inert`.
pub const DEFAULT_CLASSES: &[(&str, WriteClass)] = &[
    ("own_tasks.list", WriteClass::Free),
    ("own_tasks.create", WriteClass::Free),
    ("own_tasks.update", WriteClass::Free),
    ("own_tasks.complete", WriteClass::Free),
    ("own_tasks.delete", WriteClass::Approve),
    ("own_calendar.list", WriteClass::Free),
    ("own_calendar.create", WriteClass::Free),
    ("own_calendar.update", WriteClass::Free),
    ("own_calendar.create_with_guests", WriteClass::Approve),
    ("own_calendar.update_with_guests", WriteClass::Approve),
    ("own_calendar.delete", WriteClass::Approve),
    (ARCHIVE, WriteClass::Approve),
    ("gmail_draft", WriteClass::Free),
    ("drive_create", WriteClass::Free),
    ("workspace_edit.read_doc", WriteClass::Free),
    ("workspace_edit.read_sheet", WriteClass::Free),
    ("workspace_edit.append_doc", WriteClass::Approve),
    ("workspace_edit.replace_doc", WriteClass::Approve),
    ("workspace_edit.write_sheet", WriteClass::Approve),
    ("gmail_send", WriteClass::Approve),
    ("gmail_reply", WriteClass::Approve),
    ("gmail_send_draft", WriteClass::Approve),
    ("drive_share", WriteClass::Approve),
    ("drive_rename", WriteClass::Approve),
    ("drive_move", WriteClass::Approve),
    ("drive_trash", WriteClass::Approve),
    ("drive_upload", WriteClass::Refused),
    ("gmail_filters", WriteClass::Refused),
    ("gmail_forwarding", WriteClass::Refused),
];

/// The Google write tools classed per `action`; `[write_classes]` refuses a
/// whole-tool row for any of them (#13317), so no single row can free, say,
/// a guest event along with a plain one.
/// Test: `crate::ask::tests::google_writes_tests::a_whole_tool_row_for_a_tool_with_actions_refuses_the_table`.
pub const ACTION_TOOLS: &[&str] = &[
    TASKS_TOOL_NAME,
    CALENDAR_TOOL_NAME,
    WORKSPACE_EDIT_TOOL_NAME,
];

/// The default `<tool>.<action>` rows of `tool`, comma separated, for a
/// refusal that names the rows to write instead.
pub fn action_rows(tool: &str) -> String {
    let prefix = format!("{tool}.");
    DEFAULT_CLASSES
        .iter()
        .map(|(key, _)| *key)
        .filter(|key| key.starts_with(&prefix))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Argument keys that put guests or notifications on a calendar call.
pub const GUEST_KEYS: &[&str] = &[
    "attendees",
    "guests",
    "send_updates",
    "sendUpdates",
    "send_notifications",
    "sendNotifications",
    "notify",
];

/// Whether `name` is one of [`GOOGLE_WRITE_TOOLS`].
pub fn is_google_write(name: &str) -> bool {
    GOOGLE_WRITE_TOOLS.contains(&name)
}

/// The default class of `key`, or `None` when the table does not name it.
pub fn default_class(key: &str) -> Option<WriteClass> {
    DEFAULT_CLASSES
        .iter()
        .find(|(row, _)| *row == key)
        .map(|(_, class)| *class)
}

/// Whether a calendar call carries guests or a notification.
///
/// What: any [`GUEST_KEYS`] key that is present, not null and not an empty
/// array. Fail closed: `send_updates: "none"` or `notify: false` still
/// counts, so such a call needs the owner's approval.
/// Test: `crate::ask::tests::google_writes_tests::the_attendee_boundary_moves_a_calendar_call_to_approve`.
pub fn carries_guests(args: &Value) -> bool {
    GUEST_KEYS.iter().any(|key| match args.get(*key) {
        None | Some(Value::Null) => false,
        Some(Value::Array(items)) => !items.is_empty(),
        Some(_) => true,
    })
}

/// The class row a call of `tool` with `args` is decided by; `None` for a
/// tool that is not a Google write (its class is the whole-tool row).
///
/// What: a missing or non-string `action` gives the key `<tool>.`, which no
/// row names, so the call is refused.
/// Test: `crate::ask::tests::google_writes_tests::the_attendee_boundary_moves_a_calendar_call_to_approve`,
/// `crate::ask::tests::google_writes_tests::an_unknown_action_of_a_google_tool_is_refused`.
pub fn class_key(tool: &str, args: &Value) -> Option<String> {
    let action = args.get("action").and_then(Value::as_str).unwrap_or("");
    match tool {
        TASKS_TOOL_NAME | WORKSPACE_EDIT_TOOL_NAME => Some(format!("{tool}.{action}")),
        CALENDAR_TOOL_NAME if matches!(action, "create" | "update") && carries_guests(args) => {
            Some(format!("{tool}.{action}_with_guests"))
        }
        CALENDAR_TOOL_NAME => Some(format!("{tool}.{action}")),
        ARCHIVE | GMAIL_DRAFT_TOOL_NAME | DRIVE_CREATE_TOOL_NAME => Some(tool.to_string()),
        _ => None,
    }
}

/// The account a Google write call by `assistant` runs or is proposed
/// under, or why it is refused before it is run or proposed.
///
/// Why: #13317 (per-instance account binding) — a write runs only as the
/// account bound to this instance; the model names no account, and an
/// instance with no usable binding writes nothing and records nothing. The
/// account is recorded on a proposal so `ta approve` can refuse a rebind.
/// What: refuses any [`STEERING_KEYS`] argument, then any error of
/// [`forced_account`] over `binding` for `assistant` (a binding read for
/// another instance answers no binding); else the bound account id.
/// Test: `crate::ask::tests::google_writes_tests::a_call_naming_an_account_is_refused_before_dispatch`,
/// `crate::ask::tests::google_writes_tests::a_binding_of_another_instance_is_refused_before_dispatch`,
/// `crate::ask::tests::google_writes_tests::an_unbound_instance_records_and_runs_nothing`,
/// `crate::ask::tests::google_writes_tests::an_approve_after_a_rebind_is_refused_and_runs_nothing`.
pub fn bound_account(
    binding: &dyn AccountBinding,
    assistant: &str,
    tool: &str,
    args: &Value,
) -> Result<String, String> {
    if let Some(key) = STEERING_KEYS.iter().find(|k| args.get(**k).is_some()) {
        return Err(format!(
            "`{tool}`: `{key}` is not an argument; this assistant writes only as its own \
             bound Google account; nothing was run or proposed"
        ));
    }
    forced_account(binding, assistant, GWORKSPACE_PROVIDER).map_err(|e| {
        format!(
            "`{tool}`: no usable Google account is bound to this assistant ({e}); \
             nothing was run or proposed"
        )
    })
}
