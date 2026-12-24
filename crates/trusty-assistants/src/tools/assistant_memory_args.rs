//! The argument contract of a bound memory operation (#7360, #12453 M47).
//!
//! Why: split from `assistant_memory.rs` for the 500-SLOC cap; one contract
//! for `BoundMemory` and the ask path's own-palace tools.
//! What: [`arguments`] maps a tool call to a daemon method and arguments held
//! to the policy's namespace; [`fact_slot`] validates a `fact_key` write.
//! Test: `super::m47_tests` and `super::tests`.

use super::operation;
use crate::ask::own_hits::Held;
use crate::assistants::memory_policy::MemoryPolicy;
use serde_json::{Value, json};

/// The start of a forget error for a drawer the own palace does not hold;
/// `ask::memory_forget` reads it as "not found" (#13439).
pub(crate) const NOT_IN_PALACE: &str = "refused: that drawer is not in this assistant's palace";

pub(super) fn arguments(
    policy: &MemoryPolicy,
    name: &str,
    mut args: Value,
) -> Result<(String, Value), String> {
    let op = match operation(name) {
        "memory_store" => "memory_remember",
        "memory_search" | "search_memory" => "memory_recall",
        op => op,
    };
    let remember = matches!(op, "memory_remember" | "memory_write" | "memory_store");
    let forget = op == "memory_forget";
    // #12453 M47: a forget mutates the palace, so it is held like a write.
    let write = remember || forget;
    let supported = write
        || matches!(
            op,
            "memory_recall"
                | "memory_recall_deep"
                | "memory_recall_all"
                | "memory_list"
                | "memory_search"
                | "search_memory"
        );
    if !supported {
        return Err("This memory operation has no assistant namespace contract; use memory_remember or memory_recall".into());
    }
    let map = args
        .as_object_mut()
        .ok_or("Memory arguments must be an object")?;
    let explicit_broad = map
        .remove("across_palaces")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let wildcard = map.get("palace").and_then(Value::as_str) == Some("*");
    let broad = explicit_broad || (wildcard && policy.cross_palace_query);
    if broad && write {
        return Err("Durable writes cannot cross assistant namespaces".into());
    }
    if broad && !policy.cross_palace_query {
        return Err(
            "Enable cross-palace querying in Settings before requesting other namespaces".into(),
        );
    }
    // #7360: reject alternative scope selectors, never let them override identity.
    for key in [
        "palace",
        "palace_id",
        "namespace",
        "index",
        "index_id",
        "to_palace",
        "from_palace",
        "palaces",
    ] {
        if let Some(value) = map.get(key) {
            let own = value.as_str() == Some(policy.namespace.as_str());
            let broad_read = !write && (value.is_null() || value.as_str() == Some("*"));
            if !own && !broad_read && (write || !policy.cross_palace_query || key != "palace") {
                return Err(format!(
                    "Memory scope denied: {key} must be this assistant's namespace {}",
                    policy.namespace
                ));
            }
        }
    }
    let foreign = policy.cross_palace_query
        && !write
        && map
            .get("palace")
            .and_then(Value::as_str)
            .is_some_and(|p| p != "*" && p != policy.namespace);
    for key in [
        "palace_id",
        "namespace",
        "index",
        "index_id",
        "to_palace",
        "from_palace",
        "palaces",
    ] {
        map.remove(key);
    }
    let method = if forget {
        "memory_forget"
    } else if remember {
        "memory_remember"
    } else if broad {
        "memory_recall_all"
    } else if op == "memory_recall_all" && !policy.cross_palace_query {
        "memory_recall"
    } else {
        op
    };
    if !foreign {
        map.insert("palace".into(), json!(policy.namespace));
    }
    if method == "memory_recall_all" {
        if let Some(query) = map.remove("query") {
            map.entry("q").or_insert(query);
        }
    } else if let Some(query) = map.remove("q") {
        map.entry("query").or_insert(query);
    }
    if let Some(text) = map.remove("content") {
        map.entry("text").or_insert(text);
    }
    // #12453 M47: `fact_key`/`expires_at` reach the daemon; a slot write retires
    // the slot's prior drawer, so recall returns only the correction.
    let permitted: &[&str] = if forget {
        &["palace", "drawer_id"]
    } else if remember {
        &[
            "palace",
            "text",
            "context",
            "tags",
            "room",
            "fact_key",
            "expires_at",
        ]
    } else if method == "memory_list" {
        &["palace", "tag", "limit", "room", "wing"]
    } else {
        &["palace", "query", "q", "top_k", "room", "wing"]
    };
    map.retain(|key, _| permitted.contains(&key.as_str()));
    if method == "memory_list" {
        // #13432: an assistant never lists a retired drawer; the model cannot opt out.
        map.insert("hide_retired".into(), json!(true));
    }
    if remember {
        map.remove("allow_secret_like");
        map.insert("force".into(), json!(true));
        fact_slot(map)?;
    }
    Ok((method.into(), args))
}

/// The first `trusty-memory` release whose `memory_list` honours
/// `hide_retired` and echoes it (#13432).
// #13432: the release step must confirm this is the trusty-memory version that ships the argument.
pub(crate) const HIDE_RETIRED_SINCE: &str = "1.2.0";

/// Whether `reply`, a `memory_list` answer, confirms it hid retired drawers.
///
/// Why: #13432 — an older `trusty-memory` ignores `hide_retired` and lists
/// retired drawers, so a reply without the echo must not reach the assistant.
/// What: `Ok` only when `reply` carries `"hide_retired": true`; a missing,
/// false or non-boolean echo is an error naming [`HIDE_RETIRED_SINCE`].
/// Test: `crate::ask::tests::memory_write_tests::an_owner_list_without_the_daemon_echo_shows_no_memory`,
/// `crate::ask::tests::memory_forget_tests::forget_labels_without_the_daemon_echo_show_no_memory`,
/// `crate::ask::tests::memory_read_tests::a_wrapped_list_without_the_daemon_echo_shows_no_memory`.
pub(crate) fn hid_retired(reply: &Value) -> Result<(), String> {
    if reply.get("hide_retired") == Some(&Value::Bool(true)) {
        return Ok(());
    }
    Err(format!(
        "trusty-memory did not confirm hide_retired on memory_list, so retired memories may be \
         listed; the assistant needs trusty-memory {HIDE_RETIRED_SINCE} or newer"
    ))
}

/// How long a corrected fact stays current when the model names no expiry.
///
/// Why: #12453 M47 — the daemon retires a `fact_key` drawer after 24 hours by
/// default (ADR-0028), which suits a PR state, not "my daughter's name". An
/// assistant fact holds until the next write to its slot replaces it.
const FACT_SLOT_DAYS: i64 = 3650;

/// Validate a write's `fact_key` and give it a lifetime.
///
/// Why: a key the daemon rejects is stored as an ordinary drawer, so the old
/// fact stays current beside the new one; refusing it here lets the model fix
/// the key instead.
/// What: no `fact_key` leaves `map` unchanged (and refuses a lone
/// `expires_at`). Otherwise the key must be `<domain>:<id>/<aspect>`, each
/// segment `[A-Za-z0-9._-]`, at most 128 bytes; a missing `expires_at` is set
/// [`FACT_SLOT_DAYS`] ahead.
/// Test: `fact_key_writes_replace_and_plain_writes_accumulate`.
fn fact_slot(map: &mut serde_json::Map<String, Value>) -> Result<(), String> {
    let Some(key) = map.get("fact_key") else {
        if map.contains_key("expires_at") {
            // #13138: refused, so an expiry is never silently dropped.
            return Err(
                "refused: expires_at needs a fact_key; nothing was saved and no expiry was set"
                    .into(),
            );
        }
        return Ok(());
    };
    let key = key.as_str().ok_or("fact_key must be a string")?;
    let valid = key.len() <= 128
        && key.split_once(':').is_some_and(|(domain, rest)| {
            rest.split_once('/').is_some_and(|(id, aspect)| {
                [domain, id, aspect].iter().all(|s| {
                    !s.is_empty()
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
                })
            })
        });
    if !valid {
        return Err(format!(
            "fact_key `{key}` must be `<topic>:<subject>/<aspect>`, e.g. `person:daughter/name`"
        ));
    }
    if !map.contains_key("expires_at") {
        let until = chrono::Utc::now() + chrono::Duration::days(FACT_SLOT_DAYS);
        map.insert("expires_at".into(), json!(until.to_rfc3339()));
    }
    Ok(())
}

/// Most earlier drawers one correction may remove (#13138).
const MAX_REPLACES: usize = 10;

/// What a remember call asked for, read from its raw arguments, so its
/// result can say exactly what was done (#13138 item 5).
#[derive(Debug, Default)]
pub(super) struct WritePlan {
    /// The slot the write goes to, if any.
    slot: Option<String>,
    /// The expiry the caller named; `None` when it named none.
    expiry: Option<String>,
    /// Earlier drawers to remove once the new fact is stored.
    pub(super) replaces: Vec<String>,
}

/// The [`WritePlan`] of remember arguments `raw`.
///
/// Why: #13138 item 5 — a correction of a fact stored without a slot added a
/// second drawer and the old one stayed current.
/// What: `replaces` must be 1 to [`MAX_REPLACES`] non-blank drawer ids;
/// anything else is refused before any write. Ids are trimmed and deduplicated.
/// Test: `crate::ask::tests::memory_write_tests::a_correction_naming_the_old_drawer_leaves_one_fact`.
pub(super) fn write_plan(raw: &Value) -> Result<WritePlan, String> {
    let text = |key: &str| raw.get(key).and_then(Value::as_str).map(str::to_string);
    let mut replaces: Vec<String> = Vec::new();
    if let Some(value) = raw.get("replaces") {
        let bad = || {
            format!(
                "refused: replaces must list 1 to {MAX_REPLACES} drawer_ids from memory_list; \
                 nothing was saved"
            )
        };
        for id in value.as_array().ok_or_else(bad)? {
            let id = id.as_str().map(str::trim).filter(|id| !id.is_empty());
            let id = id.ok_or_else(bad)?.to_string();
            if !replaces.contains(&id) {
                replaces.push(id);
            }
        }
        if replaces.is_empty() || replaces.len() > MAX_REPLACES {
            return Err(bad());
        }
    }
    Ok(WritePlan {
        slot: text("fact_key"),
        expiry: text("expires_at"),
        replaces,
    })
}

impl WritePlan {
    /// The plain statement of what a stored write did, for the tool result.
    ///
    /// Why: #13439 — the model repeated this text to the owner, so drawer ids
    /// and slot names reached the reply; the ids stay in the result's own
    /// fields for a request for details.
    /// What: says the fact was saved, whether it replaces an earlier version
    /// (a slot write does) or sits beside it, whether its earlier versions
    /// were `removed` or are left for the ask turn's end (#13152), and the
    /// expiry the caller named or none. No drawer, id, slot or palace term;
    /// it ends with how to word the reply.
    /// Test: `crate::ask::tests::memory_write_tests::a_write_result_states_what_was_replaced_and_whether_it_expires`,
    /// `crate::ask::tests::memory_write_tests::a_saved_fact_result_reads_plainly_and_keeps_the_id_apart`.
    pub(super) fn outcome(&self, removed: bool) -> String {
        let mut out = match &self.slot {
            Some(_) => "Saved. It replaces any earlier version of this fact.".to_string(),
            None if self.replaces.is_empty() => "Saved as a new fact. No earlier version was \
                 replaced; any earlier version is still kept beside it."
                .to_string(),
            None => "Saved.".to_string(),
        };
        if !self.replaces.is_empty() && !removed {
            // #13152: the ask turn's end removes them, one at most.
            out.push_str(
                " The earlier version is removed after your reply, and a line then tells the \
                 owner whether that worked, so do not say it is removed; if this turn names \
                 more than one memory to remove, none is removed and the owner is asked.",
            );
        } else if !self.replaces.is_empty() {
            out.push_str(" The earlier version was removed.");
        }
        match &self.expiry {
            Some(at) => out.push_str(&format!(" It expires at {at}.")),
            None => out.push_str(" It does not expire."),
        }
        // #13439: plain words, one confirmation; ids only on request.
        out.push_str(PLAIN_REPLY);
        out
    }
}

/// How the model words a memory reply to the owner (#13439).
const PLAIN_REPLY: &str = " Tell the owner in plain words what you saved, once. \
     Do not mention drawers, ids, slots, palaces or tools unless the owner asks for details; the \
     ids are in this result.";

/// The palace whose hits alone a recall by daemon `method` may return.
///
/// Why: #13549 — the daemon folds other palaces' rulings into a recall, so a
/// read that is not an explicit cross-palace one must be held to one palace.
/// What: `None` (no filter) for a method that is not a recall, and for
/// `memory_recall_all` with the setting on. A single-palace recall is held to
/// `requested`, the palace [`arguments`] put on the call: the own one, or with
/// the setting on the one the caller named. With the setting off it is always
/// the own one. #13550: the own palace is held to the id the sharing check
/// approved (`policy.reached`; without one, the namespace itself), a palace the
/// caller named to whatever the daemon resolves it to.
/// Test: `cross_palace_tests` — the whole module.
pub(super) fn held_palace<'a>(
    policy: &'a MemoryPolicy,
    method: &str,
    requested: &'a Value,
) -> Option<Held<'a>> {
    let namespace = policy.namespace.as_str();
    let own = Held {
        palace: namespace,
        reaches: Some(policy.reached.as_deref().unwrap_or(namespace)),
    };
    // #13549: docs/specs/agent-config-five-sections.md §4.1 — reads stay in the
    // own palace; the setting permits explicit cross-palace reads only.
    match (method, policy.cross_palace_query) {
        ("memory_recall_all", true) => None,
        ("memory_recall" | "memory_recall_deep", true) => {
            Some(match requested.as_str().filter(|p| *p != namespace) {
                Some(named) => Held {
                    palace: named,
                    reaches: None,
                },
                None => own,
            })
        }
        ("memory_recall" | "memory_recall_deep" | "memory_recall_all", false) => Some(own),
        _ => None,
    }
}

// #13549: declared here, not in `assistant_memory.rs`, for its SLOC cap.
#[cfg(test)]
#[path = "assistant_memory_cross_palace_tests.rs"]
mod cross_palace_tests;
