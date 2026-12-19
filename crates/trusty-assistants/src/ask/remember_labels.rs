//! The labels and replaced drawers of a remember on an ask turn (#13543).
//!
//! Why: `text` is held to the owner's words ([`super::remember_source`]), but
//! `fact_key`, `tags` and `room` are model-authored, and a `replaces` deletes
//! a drawer when the turn ends. A label can carry a replayed fact; a drawer
//! the turn merely listed is not thereby the one a save corrects.
//! What: [`check_labels`] bounds each label by shape: a `fact_key` is
//! `<topic>:<subject>/<aspect>` with each part 1 to 20 of `a-z 0-9 _`; `room`
//! and each of at most five `tags` are one token of 1 to 24 of `A-Za-z0-9_-`.
//! A sentence cannot pass; this is a shape bound, not a vocabulary.
//! [`check_replaces`] accepts an id only when an in-turn read returned its row
//! (`memory_list`, or the memory server's list or recall) and the row is the
//! save's own slot (same `fact_key`) or the owner typed the row's whole text,
//! as whole words, in this message. A listing alone proves neither. A
//! `replaces` with any other id removes nothing: the save runs without it.
//! Test: `super::tests::remember_source_tests::bounded_labels_must_not_carry_stale_facts`,
//! `super::tests::remember_source_tests::a_replace_must_not_delete_a_drawer_that_is_merely_listed`.

use serde_json::Value;
use trusty_code::mcp::composed_name;

use super::live_state::ToolCallRecord;
use super::memory_read::{MEMORY_RECALL, MEMORY_SERVER};
use super::memory_write::MEMORY_LIST_TOOL_NAME;
use super::remember_source::fold;

/// The most tags one save may carry.
const MAX_TAGS: usize = 5;
/// The longest `room` or tag.
const MAX_TOKEN: usize = 24;
/// The longest part of a `fact_key`.
const MAX_PART: usize = 20;

/// `Ok` when every label of the save `args` holds its shape.
/// Test: `super::tests::remember_source_unit_tests::label_shapes_pass_short_tokens_and_refuse_sentences`.
pub(super) fn check_labels(args: &Value) -> Result<(), String> {
    if let Some(key) = args.get("fact_key") {
        let key = key.as_str().ok_or("fact_key is not a string")?;
        if !is_slot(key) {
            return Err(format!(
                "fact_key `{key}` must be a short `<topic>:<subject>/<aspect>` label of a-z, 0-9 and _"
            ));
        }
    }
    if let Some(room) = args.get("room") {
        let room = room.as_str().ok_or("room is not a string")?;
        if !is_token(room) {
            return Err("room is not one short token".to_string());
        }
    }
    if let Some(tags) = args.get("tags") {
        let tags = tags.as_array().ok_or("tags is not a list")?;
        if tags.len() > MAX_TAGS {
            return Err(format!("more than {MAX_TAGS} tags"));
        }
        for tag in tags {
            if !tag.as_str().is_some_and(is_token) {
                return Err("a tag is not one short token".to_string());
            }
        }
    }
    Ok(())
}

/// A slot `<topic>:<subject>/<aspect>`, each part short and lower case.
fn is_slot(key: &str) -> bool {
    let part = |s: &str| {
        !s.is_empty()
            && s.len() <= MAX_PART
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    };
    key.split_once(':').is_some_and(|(topic, rest)| {
        rest.split_once('/')
            .is_some_and(|(subject, aspect)| part(topic) && part(subject) && part(aspect))
    })
}

/// One short word: letters, digits, `_` and `-`.
fn is_token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_TOKEN
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// One drawer an in-turn read returned.
struct Row {
    id: String,
    /// The drawer's text, folded.
    content: String,
    fact_key: Option<String>,
}

/// The drawers of the save's `replaces` that must stay: empty when every id
/// names a drawer a read of this turn returned that is the save's own slot or
/// that the owner's message quotes whole. A save with no `replaces` has none.
///
/// What: `owner` is the owner's message of this turn. An id no read returned,
/// a read that was not recorded or does not parse, and a row related by
/// neither rule may not be removed, so the turn's end deletes nothing the
/// owner did not point at. One such id keeps the whole list: cut to its
/// allowed ids, a list of two would pass the one-removal rule of the turn's
/// end unasked. A drawer of the save's own slot is never in the answer, as
/// the store replaces it whatever `replaces` says. A malformed list is an
/// error.
/// Test: `super::tests::remember_source_tests::a_replace_must_not_delete_a_drawer_that_is_merely_listed`,
/// `super::tests::remember_source_unit_tests::a_row_inside_a_longer_word_is_not_typed_by_the_owner`,
/// `super::tests::remember_source_unit_tests::one_id_that_may_not_go_keeps_the_whole_replaces_list`.
pub(super) fn check_replaces(
    args: &Value,
    owner: &str,
    calls: &[ToolCallRecord],
) -> Result<Vec<String>, String> {
    let Some(ids) = args.get("replaces") else {
        return Ok(Vec::new());
    };
    let ids = ids.as_array().ok_or("replaces is not a list")?;
    let rows = read_rows(calls);
    let slot = args.get("fact_key").and_then(Value::as_str);
    let owner = fold(owner);
    let mut stay = Vec::new();
    let mut allowed = true;
    for id in ids {
        let id = id
            .as_str()
            .map(str::trim)
            .ok_or("a replaces id is not a string")?;
        let row = rows.iter().find(|row| row.id == id);
        if row.is_some_and(|row| slot.is_some() && row.fact_key.as_deref() == slot) {
            continue;
        }
        allowed &= row.is_some_and(|row| typed_whole(&owner, &row.content));
        stay.push(id.to_string());
    }
    Ok(if allowed { Vec::new() } else { stay })
}

/// Whether the folded `owner` message holds the folded `row` as whole words.
///
/// What: a letter or digit directly beside the row, or beyond one punctuation
/// mark, makes it part of a longer word (`42` in `4.42` or `42-b`). #13543:
/// this allows a delete, so a doubtful edge is no match.
/// Test: `super::tests::remember_source_unit_tests::a_row_inside_a_longer_word_is_not_typed_by_the_owner`.
fn typed_whole(owner: &str, row: &str) -> bool {
    !row.is_empty()
        && owner.match_indices(row).any(|(at, _)| {
            let before = owner.get(..at).unwrap_or_default();
            let after = owner.get(at + row.len()..).unwrap_or_default();
            !joined(before.chars().rev()) && !joined(after.chars())
        })
}

/// Whether the characters `next` to a match, nearest first, carry its word on.
fn joined(mut next: impl Iterator<Item = char>) -> bool {
    match next.next() {
        Some(c) if c.is_alphanumeric() => true,
        Some(c) if !c.is_whitespace() => next.next().is_some_and(char::is_alphanumeric),
        _ => false,
    }
}

/// Whether `name` is a read whose rows may name a drawer: the own palace's
/// `memory_list`, or the memory server's list or recall.
fn is_read(name: &str) -> bool {
    name == MEMORY_LIST_TOOL_NAME
        || name == composed_name(MEMORY_SERVER, MEMORY_LIST_TOOL_NAME)
        || name == composed_name(MEMORY_SERVER, MEMORY_RECALL)
}

/// The rows of every successful read in `calls`. A result that is not JSON
/// has none. The rows are `result.drawers[]` or `result.results[]`, or the
/// same arrays at the top, as a server that sends no wrapper does.
fn read_rows(calls: &[ToolCallRecord]) -> Vec<Row> {
    let mut rows = Vec::new();
    for call in calls.iter().filter(|c| c.ok && is_read(&c.name)) {
        let Ok(value) = serde_json::from_str::<Value>(&call.text) else {
            continue;
        };
        let root = value.get("result").unwrap_or(&value);
        for key in ["drawers", "results"] {
            for row in root
                .get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let Some(id) = row.get("drawer_id").and_then(Value::as_str) else {
                    continue;
                };
                rows.push(Row {
                    id: id.to_string(),
                    content: fold(
                        row.get("content")
                            .and_then(Value::as_str)
                            .unwrap_or_default(),
                    ),
                    fact_key: row
                        .get("fact_key")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                });
            }
        }
    }
    rows
}
