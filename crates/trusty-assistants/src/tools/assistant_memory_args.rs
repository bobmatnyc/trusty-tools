//! The argument contract of a bound memory operation (#7360, #12453 M47).
//!
//! Why: split from `assistant_memory.rs` for the 500-SLOC cap; one contract
//! for `BoundMemory` and the ask path's own-palace tools.
//! What: [`arguments`] maps a tool call to a daemon method and arguments held
//! to the policy's namespace; [`fact_slot`] validates a `fact_key` write.
//! Test: `super::m47_tests` and `super::tests`.

use super::operation;
use crate::assistants::memory_policy::MemoryPolicy;
use serde_json::{Value, json};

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
    if remember {
        map.remove("allow_secret_like");
        map.insert("force".into(), json!(true));
        fact_slot(map)?;
    }
    Ok((method.into(), args))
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
            return Err("expires_at needs a fact_key".into());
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
