//! Which sources each ask tool can read or change (#13309).
//!
//! Why: [`super::source_calls`] says that no lookup ran in a source, which is
//! false when a tool that reads the source succeeded; a tool name alone does
//! not tell.
//! What: [`Source`] and the table behind [`sources_of`].
//! Test: `super::tests::source_calls_tests::every_registered_tool_is_assigned_on_purpose`.

use Source::{Calendar, Document, Drive, Mail, Slack};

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
    pub(super) const ALL: [Self; 5] = [Drive, Mail, Calendar, Slack, Document];

    /// The line for this source; `outcome` is one of [`OUTCOMES`].
    pub(super) fn line(self, outcome: &str) -> String {
        let label = match self {
            Drive => "Drive",
            Mail => "mail",
            Calendar => "calendar",
            Slack => "Slack",
            Document => "document",
        };
        format!("No {label} lookup {outcome} in this turn.")
    }
}

/// No call ran, or each one that ran failed.
pub(super) const OUTCOMES: [&str; 2] = ["ran", "succeeded"];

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
        // Tasks, handoffs, trains and the engine's own state.
        &[
            "about_me",
            "get_train_alerts",
            "get_train_schedule",
            "granola_sync_status",
            "handoff_status",
            "memory_forget",
            "memory_remember",
            "own_tasks",
            "propose_handoff",
            "service_directory",
            "task_lists",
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
