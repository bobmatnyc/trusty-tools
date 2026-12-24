import SwiftUI

/// One row of the step table (#14098): a step's words and its icon on every surface.
struct StepRow: Decodable, Equatable {
    let key: String
    let label: String
    /// The SF Symbol the Mac, iPhone and iPad apps draw.
    let symbol: String
    /// The Lucide icon the web chat draws.
    let lucide: String
    let tools: [String]
}

/// Why: every surface must show the same words and icon for the same step.
/// What: the same JSON as `STEP_TABLE` in `prototype/chat/static/index.html`, and the one
/// lookup from an event kind and tool name to a row. Only a tool's name is ever read.
/// Test: `StepTableTests`, and `test_step_row.TableTests` for the match with the web chat.
enum StepTable {
    static let rows: [StepRow] = (try? JSONDecoder().decode([StepRow].self, from: Data(json.utf8))) ?? []

    /// The row with `key`; the neutral tool row for an unknown key.
    static func row(_ key: String) -> StepRow {
        rows.first { $0.key == key }
            ?? StepRow(key: "tool", label: "Using a tool", symbol: "wrench.and.screwdriver", lucide: "wrench", tools: [])
    }

    /// The row of a step event; `nil` for a kind that is not a step.
    static func row(kind: String, name: String?) -> StepRow? {
        switch kind {
        case "inference": return row("thinking")
        case "delegation", "handoff": return row("delegate")
        case "tool":
            let bare = TurnStep.bareToolName(name) ?? ""
            if let known = rows.first(where: { $0.tools.contains(bare.lowercased()) }) { return known }
            let neutral = row("tool")
            guard let label = readable(bare) else { return neutral }
            return StepRow(key: neutral.key, label: label, symbol: neutral.symbol, lucide: neutral.lucide, tools: [])
        default: return nil
        }
    }

    /// An unknown tool's name as words, or `nil` when it could be an address, a path or an id.
    /// The web chat's `readableTool` follows the same rules; `step_cases.json` checks both.
    static func readable(_ name: String) -> String? {
        guard name.range(of: "^[A-Za-z][A-Za-z0-9_-]{1,39}\\z", options: .regularExpression) != nil,
              name.range(of: "[0-9]{4}", options: .regularExpression) == nil else { return nil }
        let words = name.replacingOccurrences(of: "([a-z0-9])([A-Z])", with: "$1 $2", options: .regularExpression)
            .lowercased().split(whereSeparator: { "_- ".contains($0) })
        let odd = words.contains { $0.count > 16 || ($0.count >= 8 && $0.contains(where: \.isNumber)) }
        let text = words.joined(separator: " ")
        guard !odd, !text.isEmpty, text != "tool" else { return nil }
        return text.prefix(1).uppercased() + text.dropFirst()
    }

    // step-table:begin
    static let json = #"""
[
 {"key": "send", "label": "Sending", "symbol": "paperplane", "lucide": "send", "tools": []},
 {"key": "upload", "label": "Uploading files", "symbol": "square.and.arrow.up", "lucide": "upload", "tools": []},
 {"key": "wait", "label": "Waiting for a reply", "symbol": "hourglass", "lucide": "hourglass", "tools": []},
 {"key": "check", "label": "Checking the saved reply", "symbol": "arrow.clockwise", "lucide": "refresh-cw", "tools": []},
 {"key": "stop", "label": "Stopping", "symbol": "stop.circle", "lucide": "circle-stop", "tools": []},
 {"key": "reply", "label": "Writing the reply", "symbol": "square.and.pencil", "lucide": "square-pen", "tools": []},
 {"key": "thinking", "label": "Thinking", "symbol": "brain", "lucide": "brain", "tools": []},
 {"key": "delegate", "label": "Delegating work", "symbol": "person.2", "lucide": "users", "tools": ["delegate_to_agent"]},
 {"key": "handoff", "label": "Proposing a handoff", "symbol": "person.2", "lucide": "users", "tools": ["propose_handoff"]},
 {"key": "mail-read", "label": "Reading mail", "symbol": "envelope.open", "lucide": "mail-open", "tools": ["gmail_read", "get_gmail_message_content"]},
 {"key": "mail-search", "label": "Searching mail", "symbol": "envelope", "lucide": "mail", "tools": ["gmail_search", "gmail_list_messages", "search_gmail_messages", "search_email", "meeting_invite_find"]},
 {"key": "mail-draft", "label": "Drafting mail", "symbol": "pencil.line", "lucide": "pen-line", "tools": ["gmail_draft", "create_draft"]},
 {"key": "mail-work", "label": "Working on mail", "symbol": "envelope", "lucide": "mail", "tools": ["gmail", "compose_email", "send_email", "send_mail", "gmail_send", "gmail_send_draft", "send_draft"]},
 {"key": "slack-read", "label": "Reading Slack", "symbol": "bubble.left.and.bubble.right", "lucide": "messages-square", "tools": ["slack_read_thread", "slack_read_channel", "slack_list_channels"]},
 {"key": "slack-search", "label": "Searching Slack", "symbol": "bubble.left.and.bubble.right", "lucide": "messages-square", "tools": ["slack_search", "slack_search_messages", "slack_search_channels"]},
 {"key": "calendar", "label": "Checking the calendar", "symbol": "calendar", "lucide": "calendar", "tools": ["calendar_list_events", "get_events", "list_events", "calendar_availability", "calendar_conflicts", "schedule_agenda"]},
 {"key": "calendar-use", "label": "Using the calendar", "symbol": "calendar", "lucide": "calendar", "tools": ["calendar", "own_calendar"]},
 {"key": "memory", "label": "Checking memory", "symbol": "archivebox", "lucide": "archive", "tools": ["memory_recall", "memory_recall_all", "memory_recall_deep", "memory_list", "memory_search", "search_memory", "recall_memories", "kg_query"]},
 {"key": "memory-save", "label": "Saving to memory", "symbol": "bookmark", "lucide": "bookmark", "tools": ["memory_remember", "memory_note", "memory_write", "memory_store", "store_memory", "create_memory", "kg_assert"]},
 {"key": "web", "label": "Searching the web", "symbol": "globe", "lucide": "globe", "tools": ["web_search"]},
 {"key": "doc-search", "label": "Searching documents", "symbol": "doc.text.magnifyingglass", "lucide": "file-search", "tools": ["search_docs", "search_documents", "search_drive_files", "okg_search"]},
 {"key": "doc-read", "label": "Reading a document", "symbol": "doc.text", "lucide": "file-text", "tools": ["document_read", "document_text", "get_document", "get_document_structure", "read_doc", "read_file", "read_saved_markdown", "get_drive_file_content"]},
 {"key": "doc-write", "label": "Writing a document", "symbol": "doc.badge.plus", "lucide": "file-plus", "tools": ["create_document", "write_file", "save_markdown"]},
 {"key": "doc-work", "label": "Working on a document", "symbol": "doc.text", "lucide": "file-text", "tools": ["workspace_edit"]},
 {"key": "sheet", "label": "Reading a sheet", "symbol": "tablecells", "lucide": "table", "tools": ["read_sheet", "read_values", "get_spreadsheet"]},
 {"key": "train", "label": "Checking trains", "symbol": "tram", "lucide": "train-front", "tools": ["get_train_schedule", "get_train_alerts"]},
 {"key": "weather", "label": "Checking the weather", "symbol": "cloud.sun", "lucide": "cloud-sun", "tools": ["get_weather"]},
 {"key": "tasks", "label": "Checking tasks", "symbol": "checklist", "lucide": "list-checks", "tools": ["task_list", "task_lists", "list_tasks"]},
 {"key": "tasks-use", "label": "Using tasks", "symbol": "checklist", "lucide": "list-checks", "tools": ["own_tasks"]},
 {"key": "tool", "label": "Using a tool", "symbol": "wrench.and.screwdriver", "lucide": "wrench", "tools": []}
]
"""#
    // step-table:end
}
