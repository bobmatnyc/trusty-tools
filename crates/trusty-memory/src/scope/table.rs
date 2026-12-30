//! The one table mapping every method and tool to a scope rule (#14699).
//!
//! Why: requests arrive three ways — the `tools/call` envelope, a bare tool
//! name, and the folded `memory.*` methods that never pass `dispatch_tool` —
//! so the scope check needs every name, not the palace-open gate's list. A
//! name missing here is denied, and `every_method_and_tool_has_a_scope_rule`
//! fails on it.
//! What: [`classify_method`] for a wire method (a bare tool name falls
//! through to [`classify_tool`]); [`Rule`] says which argument names the
//! palace and whether the call reads or writes.
//! Test: `every_method_and_tool_has_a_scope_rule`.

use super::Access;

/// How a call is scoped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    /// Protocol or liveness: touches no palace data. Not audited.
    Open,
    /// The `tools/call` envelope: scoped by the tool it names.
    Envelope,
    /// Names palaces in `keys`; each one present must be in scope. When none
    /// is present and `default` is set, the handler falls back to the daemon
    /// default (or answers an index of palaces).
    Palace {
        /// The argument keys that name a palace.
        keys: &'static [&'static str],
        /// Read or write.
        access: Access,
        /// Whether an omitted palace falls back to a default.
        default: bool,
        /// Whether the call may name a palace that does not exist yet.
        creates: bool,
    },
    /// An append-only message into the palace `key` names (F8): allowed for
    /// Bound and External.
    Inbox {
        /// The argument naming the recipient palace.
        key: &'static str,
    },
    /// The cross-palace recall: Bound searches its own and granted palaces.
    RecallAll,
    /// Daemon-wide data (every palace, the activity feed, admin): External
    /// only.
    Global(Access),
}

const P: &[&str] = &["palace"];
const ID: &[&str] = &["palace_id"];

const fn read(keys: &'static [&'static str], default: bool) -> Rule {
    Rule::Palace {
        keys,
        access: Access::Read,
        default,
        creates: false,
    }
}

const fn write(keys: &'static [&'static str], default: bool) -> Rule {
    Rule::Palace {
        keys,
        access: Access::Write,
        default,
        creates: false,
    }
}

/// Every MCP tool, by name.
const TOOLS: &[(&str, Rule)] = &[
    ("add_alias", write(P, true)),
    ("chat_asset_capabilities", Rule::Open),
    ("chat_asset_get", read(P, true)),
    ("chat_asset_put", write(P, true)),
    ("chat_session_add_turn", write(P, true)),
    ("chat_session_create", write(P, true)),
    ("chat_session_delete", write(P, true)),
    ("chat_session_get", read(P, true)),
    ("chat_session_list", read(P, true)),
    ("chat_session_recall", read(P, true)),
    ("chat_turn_append", write(P, true)),
    ("console_metrics", Rule::Global(Access::Read)),
    ("discover_aliases", write(P, true)),
    ("dream_consolidate_room", write(P, true)),
    ("get_prompt_context", Rule::Global(Access::Read)),
    ("kg_assert", write(P, true)),
    ("kg_bootstrap", write(P, true)),
    ("kg_gaps", read(P, true)),
    ("kg_list_subjects", read(P, true)),
    ("kg_query", read(P, true)),
    ("kg_retract_triple", write(P, true)),
    ("list_prompt_facts", Rule::Global(Access::Read)),
    ("memory_forget", write(P, true)),
    ("memory_list", read(P, true)),
    ("memory_note", write(P, true)),
    ("memory_recall", read(P, true)),
    ("memory_recall_all", Rule::RecallAll),
    ("memory_recall_deep", read(P, true)),
    ("memory_remember", write(P, true)),
    ("memory_send_message", Rule::Inbox { key: "to_palace" }),
    ("palace_backup", write(P, true)),
    ("palace_compact", write(P, true)),
    (
        "palace_create",
        Rule::Palace {
            keys: &["name"],
            access: Access::Write,
            default: false,
            creates: true,
        },
    ),
    ("palace_delete", write(ID, false)),
    ("palace_dream", write(P, true)),
    ("palace_embed_sweep", Rule::Global(Access::Write)),
    ("palace_info", read(P, true)),
    ("palace_list", Rule::Global(Access::Read)),
    ("palace_migrate", write(P, true)),
    ("palace_reembed", write(P, true)),
    (
        "palace_rename",
        Rule::Palace {
            keys: &["palace_id", "new_id"],
            access: Access::Write,
            default: false,
            creates: true,
        },
    ),
    ("palace_unalias", write(P, true)),
    ("palace_update", write(ID, false)),
    ("palace_verify_embedded", read(P, true)),
    ("remove_prompt_fact", Rule::Global(Access::Write)),
    ("room_create", write(P, true)),
    ("room_list", read(P, true)),
    ("room_rename", write(P, true)),
    ("task_add", write(P, true)),
    ("task_complete", write(P, true)),
    ("task_list", read(P, true)),
    ("upgrade", Rule::Global(Access::Write)),
    ("wing_create", write(P, true)),
    ("wing_list", read(P, true)),
    ("wing_rename", write(P, true)),
];

/// Every wire method that is not a bare tool name.
const METHODS: &[(&str, Rule)] = &[
    ("hook_fired", write(ID, false)),
    ("initialize", Rule::Open),
    ("memory.activity", Rule::Global(Access::Read)),
    ("memory.activity_stream", Rule::Global(Access::Read)),
    ("memory.admin_stop", Rule::Global(Access::Write)),
    ("memory.chat", Rule::Global(Access::Read)),
    ("memory.chat_providers", Rule::Open),
    ("memory.config", Rule::Global(Access::Read)),
    ("memory.drawer_create", write(ID, false)),
    ("memory.drawer_delete", write(ID, false)),
    ("memory.drawer_get", read(ID, false)),
    ("memory.drawers_list", read(ID, false)),
    ("memory.dream_run", Rule::Global(Access::Write)),
    ("memory.dream_status", Rule::Global(Access::Read)),
    ("memory.health", Rule::Open),
    ("memory.kg_all", read(ID, false)),
    ("memory.kg_count", read(ID, false)),
    ("memory.kg_delete_triple", write(ID, false)),
    ("memory.kg_graph", read(ID, false)),
    ("memory.kg_graph_neighbors", read(ID, false)),
    ("memory.kg_graph_seed", read(ID, false)),
    ("memory.kg_subjects_with_counts", read(ID, false)),
    ("memory.logs_tail", Rule::Global(Access::Read)),
    ("memory.message_mark_read", write(P, false)),
    ("memory.message_send", Rule::Inbox { key: "to_palace" }),
    ("memory.messages_list", read(P, false)),
    ("memory.palace_dream_status", read(ID, false)),
    ("memory.palace_get", read(ID, false)),
    ("memory.palace_unload", write(ID, false)),
    ("memory.palaces_list", Rule::Global(Access::Read)),
    ("memory.protocol", Rule::Open),
    ("memory.remember_async", write(P, true)),
    ("memory.status", Rule::Global(Access::Read)),
    ("notifications/cancelled", Rule::Open),
    ("notifications/initialized", Rule::Open),
    ("ping", Rule::Open),
    ("rpc.discover", Rule::Open),
    ("tools/call", Rule::Envelope),
    ("tools/list", Rule::Open),
];

/// The rule for an MCP tool name, or `None` (denied).
pub fn classify_tool(name: &str) -> Option<Rule> {
    TOOLS.iter().find(|(n, _)| *n == name).map(|(_, r)| *r)
}

/// The rule for a wire method: a listed method, else a bare tool name.
pub fn classify_method(method: &str) -> Option<Rule> {
    METHODS
        .iter()
        .find(|(n, _)| *n == method)
        .map(|(_, r)| *r)
        .or_else(|| classify_tool(method))
}

/// Every name the table knows, for the partition test.
#[cfg(test)]
pub(crate) fn known_names() -> impl Iterator<Item = &'static str> {
    TOOLS.iter().chain(METHODS).map(|(n, _)| *n)
}
