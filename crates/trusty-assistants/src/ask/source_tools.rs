//! Which sources each ask tool can read or change (#13309).
//!
//! Why: [`super::source_calls`] says that no lookup ran in a source, which is
//! false when a tool that reads the source was called; a tool name alone does
//! not tell.
//! What: [`Source`] and the table behind [`sources_of`]; #13773:
//! [`reads_nothing`] for the answer guards.
//! Test: `super::tests::source_calls_tests::every_registered_tool_is_assigned_on_purpose`.

use Source::{Calendar, Document, Drive, Mail, Slack};

use super::time_overlap::TIME_OVERLAP_TOOL_NAME;

/// The tools that read nothing: they compute from their arguments alone. An
/// empty source list in [`TOOLS`] does not say this; a task read has one too.
const READS_NOTHING: &[&str] = &[TIME_OVERLAP_TOOL_NAME];

/// Whether a successful call of `name` is no read.
///
/// Why: #13773 — the answer guards take any successful call as evidence that
/// something was looked up, so a computation backed unsupported claims.
/// What: true for [`READS_NOTHING`]; a guard then counts the call as no call.
/// Test: `super::tests::reads_nothing_tests` — one test per guard.
pub(super) fn reads_nothing(name: &str) -> bool {
    READS_NOTHING.contains(&name)
}

/// A source a request can name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Source {
    Drive,
    Mail,
    Calendar,
    Slack,
    /// A document wherever it is kept.
    Document,
}

impl Source {
    /// The line that says that no call read this source.
    pub(super) fn line(self) -> String {
        let label = match self {
            Drive => "Drive",
            Mail => "mail",
            Calendar => "calendar",
            Slack => "Slack",
            Document => "document",
        };
        format!("No {label} lookup ran in this turn.")
    }
}

/// The sources each tool can read or change, by server ("" is built in).
///
/// Why: a tool name does not tell what it reads: `meeting_invite_find`
/// searches Gmail, and `web_search` finds documents.
/// What: each tool is assigned here by its whole name; an empty list says
/// that it serves no source on purpose.
/// Test: `super::tests::source_calls_tests::every_registered_tool_is_assigned_on_purpose`.
const TOOLS: &[(&str, &[&str], &[Source])] = &[
    (
        "",
        &[
            "okg_search",
            "read_saved_markdown",
            "save_markdown",
            "web_search",
            // Memory holds text of any origin.
            "memory_list",
        ],
        &[Document],
    ),
    ("", &["drive_create", "workspace_edit"], &[Drive, Document]),
    ("", &["send_email", "gmail_draft", "gmail_archive"], &[Mail]),
    (
        "",
        // Both search Gmail for the invitation.
        &["meeting_invite_find", "meeting_invite_add_private_copy"],
        &[Mail, Calendar],
    ),
    (
        "",
        &[
            "calendar_availability",
            "calendar_conflicts",
            "own_calendar",
            "owner_event_reschedule",
            "schedule_agenda",
        ],
        &[Calendar],
    ),
    (
        "",
        // Tasks, handoffs, messages to the Architect (#14492), trains, the
        // engine's own state and typed-time arithmetic (#13773: reads no source).
        &[
            "about_me",
            "architect_requests",
            "get_train_alerts",
            "get_train_schedule",
            "granola_sync_status",
            "handoff_status",
            "memory_forget",
            "memory_remember",
            "message_architect",
            "own_tasks",
            "propose_handoff",
            "service_directory",
            "task_lists",
            "time_overlap",
        ],
        &[],
    ),
    (
        "gworkspace",
        &["list_accounts"],
        &[Drive, Mail, Calendar, Document],
    ),
    (
        "gworkspace",
        // A message can carry the document.
        &[
            "search_gmail_messages",
            "get_gmail_message_content",
            "list_message_attachments",
        ],
        &[Mail, Document],
    ),
    (
        "gworkspace",
        &[
            "list_drive_contents",
            "search_drive_files",
            "list_shared_drives",
            "get_document",
            "get_document_structure",
            "get_document_named_styles",
            "find_tables_in_document",
            "get_spreadsheet",
            "get_slides",
        ],
        &[Drive, Document],
    ),
    (
        "gworkspace",
        &["query_free_busy", "manage_events"],
        &[Calendar],
    ),
    ("gworkspace", &["list_tasks"], &[]),
    (
        "slack-mcp",
        &[
            "slack_search_messages",
            "slack_read_channel",
            "slack_read_thread",
            "slack_search_channels",
            "slack_list_channels",
            "slack_search_users",
            "slack_get_user",
        ],
        &[Slack, Document],
    ),
    (
        "trusty-search",
        &[
            "search",
            "search_lexical",
            "search_semantic",
            "search_kg",
            "grep",
            "typeahead",
            "get_call_chain",
            "list_chunks",
        ],
        &[Document],
    ),
    (
        "trusty-memory",
        &[
            "memory_recall",
            "memory_list",
            "kg_query",
            "kg_list_subjects",
        ],
        &[Document],
    ),
    (
        "trusty-mpm",
        &["session_list", "session_status", "project_list"],
        &[],
    ),
    (
        "trusty-things",
        &[
            "locations_list",
            "rooms_list",
            "devices_list",
            "device_get",
            "devices_active",
            "devices_battery",
            "scenes_list",
            "rules_list",
            "routines_list",
        ],
        &[],
    ),
    (
        "metro-north",
        &["metro_north_departures", "metro_north_alerts"],
        &[],
    ),
];

/// The sources the tool registered as `name` serves; `None` when [`TOOLS`]
/// does not list it.
/// Test: `super::tests::source_calls_tests::every_registered_tool_is_assigned_on_purpose`.
pub(super) fn sources_of(name: &str) -> Option<&'static [Source]> {
    let (server, tool) = name
        .strip_prefix("mcp__")
        .and_then(|rest| rest.rsplit_once("__"))
        .unwrap_or(("", name));
    TOOLS
        .iter()
        .find(|(s, tools, _)| *s == server && tools.contains(&tool))
        .map(|(_, _, sources)| *sources)
}
