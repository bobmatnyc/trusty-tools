//! The ask path's `memory_forget`: pending in the turn, settled at its end (#13152).
//!
//! Why: on "Forget my test marker" the model forgot two drawers, one id per
//! call, and both were lost without the owner being asked which one he meant.
//! One call cannot know that a second will follow, so no single call may
//! decide alone: the decision waits until the turn's calls are all known.
//! What: a forget call with `drawer_id` or `drawer_ids` deletes nothing; it
//! answers `pending`. When the turn ends, [`settle`] reads the pending ids
//! from the turn's call records. One distinct drawer is deleted and the
//! answer says so; a failed delete says it was not forgotten. #13235: a delete
//! trusty-memory answers `-32008` (removed, audit record not written) says
//! the forget is not confirmed. #13439: every settle line is plain owner
//! language with no drawer or id; the ids stay in the tool results and in
//! `memory_list`. Several delete nothing: the answer shows each one's text
//! and asks, and [`approval::propose`] records "forget all of them", which the engine shows as the pending action. After
//! the owner's yes, a call with those `drawer_ids` and the `approval_id`
//! passes [`approval::permission`] and deletes them at once. A correction's
//! `replaces` on this path is left for the turn's end too, and its ids count
//! with the queued forgets, so no turn removes two drawers unasked.
//! Test: `super::tests::memory_forget_tests` — the whole module.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};
use trusty_code::tools::ToolResult;

use super::approval::{self, ApprovalCtx};
use super::live_state::ToolCallRecord;
use super::memory_read::own_palace_of;
use super::memory_write::{
    MEMORY_FORGET_TOOL_NAME, MEMORY_REMEMBER_TOOL_NAME, Reached, socket, write_palace,
};
use super::owner_turns::AskTurn;
use super::writing::with_note;
use crate::assistants::AssistantHome;
use crate::tools::assistant_memory::args::NOT_IN_PALACE;
use crate::tools::assistant_memory::{REPLACES_PENDING, UNAUDITED_REMOVAL, execute_in_palace};

/// The approval kind of "forget all of these drawers".
pub(crate) const FORGET_KIND: &str = "memory_forget";
/// The most drawers one call may name.
const MAX_DRAWERS: usize = 20;
/// The status a forget call answers before the turn's end decides.
const PENDING: &str = "pending";
/// What a pending call tells the model.
/// #13439: the model said "Done" while the forget was only pending.
/// #13439 review: it names no time of completion, so the reply promises none.
const PENDING_NOTE: &str = "Not forgotten yet. Your reply comes first; the owner then gets one \
     line saying whether it worked. So do not say it is forgotten or done, and do not say when \
     it will be: say nothing about the outcome. If this turn names more than one memory to \
     forget, none is forgotten and the owner is asked which one. Speak in plain words; mention \
     drawers or ids only when the owner asks for details.";

/// The line a confirmed forget adds (#13439).
pub(crate) const FORGOTTEN: &str = "I've forgotten that.";
/// The line a forget of a memory the own palace does not hold adds (#13439).
pub(crate) const NOT_FOUND: &str = "I couldn't find that in my memory, so nothing was forgotten.";
/// The line a failed delete adds (#13439).
pub(crate) const NOT_FORGOTTEN: &str =
    "Something went wrong, so I couldn't forget that. It is still in my memory.";
/// The line a delete adds that removed it without its audit record (#13235, #13439).
pub(crate) const NOT_CONFIRMED: &str = "I removed it, but I couldn't confirm the removal was \
     recorded, so I can't promise it is fully forgotten.";
/// The line a turn adds whose own palace could not be opened (#13439).
pub(crate) const NOTHING_FORGOTTEN: &str =
    "Something went wrong, so I couldn't reach my memory and nothing was forgotten.";

/// A word saying a forget is done: "forgot", "deleted", "done" (#13439).
static DONE_CLAIM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:forgot|forgotten|deleted|removed|erased|cleared|done)\b")
        .expect("static regex")
});
/// A word that turns a [`DONE_CLAIM`] sentence into "not done" (#13439).
static NEGATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:not|never|no|nothing|yet|cannot)\b|n['’]t\b").expect("static regex")
});
/// A future or in-progress marker: a sentence holding one promises the
/// forget and never confirms it (#13439 review).
static PROMISE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:will|shall|going\s+to|about\s+to|being|after|once|when|soon)\b|['’]ll\b")
        .expect("static regex")
});
/// A request or subjunctive marker: "I've requested", "I asked", "should be
/// removed", "to be deleted". A sentence holding one asks for the forget and
/// never confirms it; "has been removed" is no match (#13439).
static REQUESTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\bI(?:['’]ve|\s+have)?\s+(?:requested|asked)\b|\bbe\s+(?:forgotten|deleted|removed|erased|cleared|done)\b",
    )
    .expect("static regex")
});

/// The forget schema the ask offers.
/// Test: `super::tests::memory_forget_tests::the_owners_yes_forgets_every_listed_drawer`.
pub(super) fn schema() -> Value {
    json!({"type":"function","function":{"name":MEMORY_FORGET_TOOL_NAME,
        "description":"Forget something in this assistant's own memory, by the drawer_id memory_list shows. It is not forgotten until the owner gets a line after your reply saying whether it worked, so do not say it is forgotten or done, or when it will be. Forget only the one memory the owner meant; if this turn names more than one, none is forgotten and the owner is asked. After the owner replies yes to that question, call once with drawer_ids (every one asked about) and approval_id. Speak in plain words; mention drawers or ids only when the owner asks for details.",
        "parameters":{"type":"object","additionalProperties":false,"properties":{
            "drawer_id":{"type":"string","minLength":1},
            "drawer_ids":{"type":"array","items":{"type":"string","minLength":1},"minItems":1,"maxItems":MAX_DRAWERS},
            "approval_id":{"type":"string","minLength":1}}}}})
}

/// What one forget call asks for.
#[derive(Debug, PartialEq, Eq)]
enum Request {
    /// Queue these drawers for the turn's end.
    Queue(Vec<String>),
    /// Delete these drawers now, under the owner's approval `approval`.
    Approved { ids: Vec<String>, approval: String },
}

/// The [`Request`] `args` makes: `drawer_id` or `drawer_ids` (not both), plus
/// `approval_id` only beside `drawer_ids`. Ids are sorted and deduplicated.
fn request(args: &Value) -> Result<Request, String> {
    fn text(v: &Value) -> Option<&str> {
        v.as_str().map(str::trim).filter(|s| !s.is_empty())
    }
    let one = args.get("drawer_id").map(|v| text(v).ok_or("drawer_id"));
    let many = args.get("drawer_ids").map(|v| {
        let ids = v.as_array().ok_or("drawer_ids")?;
        ids.iter()
            .map(|id| text(id).map(str::to_string).ok_or("drawer_ids"))
            .collect::<Result<Vec<_>, _>>()
    });
    let approval = args
        .get("approval_id")
        .map(|v| text(v).ok_or("approval_id"));
    let refuse = |why: &str| Err(format!("refused: {why}; nothing was forgotten"));
    let mut ids = match (one, many) {
        (Some(Ok(id)), None) => vec![id.to_string()],
        (None, Some(Ok(ids))) if !ids.is_empty() && ids.len() <= MAX_DRAWERS => ids,
        (Some(Err(f)), _) | (_, Some(Err(f))) => return refuse(&format!("{f} is not valid")),
        _ => return refuse("name drawer_id, or drawer_ids, and not both"),
    };
    ids.sort();
    ids.dedup();
    match approval {
        None => Ok(Request::Queue(ids)),
        Some(Ok(_)) if args.get("drawer_id").is_some() => {
            refuse("approval_id goes with drawer_ids")
        }
        Some(Ok(approval)) => Ok(Request::Approved {
            ids,
            approval: approval.to_string(),
        }),
        Some(Err(f)) => refuse(&format!("{f} is not valid")),
    }
}

/// Run one forget call of `assistant` in palace `own`, for `home`'s turn.
/// A failed call is `Err`: how far it got (#13439 review) and the raw reason.
/// Test: `super::tests::memory_forget_tests::two_forgets_in_one_turn_delete_nothing_and_list_both`,
/// `super::tests::memory_forget_tests::the_owners_yes_forgets_every_listed_drawer`,
/// `super::tests::memory_forget_tests::a_forget_refused_before_any_delete_says_nothing_was_forgotten`.
pub(super) async fn execute(
    home: &AssistantHome,
    assistant: &str,
    own: &str,
    args: Value,
) -> Result<ToolResult, (Reached, String)> {
    match request(&args) {
        Err(e) => Err((Reached::NotRun, e)),
        // #13152: no single call decides; `settle` does at the turn's end.
        // #13439: `forgotten: false`, so the model never reports it done.
        Ok(Request::Queue(ids)) => Ok(ToolResult::ok(
            json!({"status":PENDING,"forgotten":false,"drawer_ids":ids,"note":PENDING_NOTE})
                .to_string(),
        )),
        Ok(Request::Approved { ids, approval }) => {
            let ctx = ApprovalCtx {
                home: home.path().to_path_buf(),
                instance: assistant.to_string(),
                turn: AskTurn::current_or(String::new()),
                account: own.to_string(),
            };
            let payload = json!({ "drawer_ids": ids });
            let granted = tokio::task::spawn_blocking(move || {
                approval::permission(&ctx, FORGET_KIND, &approval, &payload)
            })
            .await;
            // #13439 review: a refused approval runs no delete.
            match granted {
                Ok(Ok(_)) => forget_all(assistant, own, &ids).await,
                Ok(Err(refused)) => Err((
                    Reached::NotRun,
                    format!("refused: {refused}; nothing was forgotten"),
                )),
                Err(e) => Err((
                    Reached::NotRun,
                    format!("refused: the approval check failed ({e}); nothing was forgotten"),
                )),
            }
        }
    }
}

/// Delete each of `ids` now; an error names what was and was not deleted.
/// #13235: a removal trusty-memory could not audit stops the run, since the
/// next one would go unrecorded too. #13439 review: a run that stops after a
/// confirmed delete got [`Reached::Partway`]; one that stops at its first is
/// [`Reached::Unknown`].
/// Test: `super::tests::memory_forget_tests::an_approved_forget_that_stops_partway_says_some_was_forgotten`,
/// `super::tests::memory_forget_tests::an_approved_forget_stops_at_a_removal_that_could_not_be_audited`.
async fn forget_all(
    assistant: &str,
    own: &str,
    ids: &[String],
) -> Result<ToolResult, (Reached, String)> {
    let mut deleted = Vec::new();
    for (n, id) in ids.iter().enumerate() {
        let failed = match delete(assistant, own, id).await {
            Ok(Removal::Audited) => {
                deleted.push(id.clone());
                continue;
            }
            Ok(Removal::Unaudited(e)) => format!(
                "Drawer {id}: {e}. Deleted before it: {deleted:?}. Not attempted: {:?}",
                &ids[n + 1..]
            ),
            Err(e) => format!("Drawer {id} was not forgotten: {e}. Deleted before it: {deleted:?}"),
        };
        let reached = if deleted.is_empty() {
            Reached::Unknown
        } else {
            Reached::Partway
        };
        return Err((reached, failed));
    }
    Ok(ToolResult::ok(
        json!({"status":"deleted","drawer_ids":deleted}).to_string(),
    ))
}

/// Why/What: a delete that removed the drawer, with or without its audit
/// record; a delete that removed nothing is an `Err`, never a `Removal`.
/// Test: `super::tests::memory_forget_tests::a_not_found_forget_logs_no_removal`.
#[derive(Debug)]
enum Removal {
    /// Removed, with trusty-memory's audit record.
    Audited,
    /// #13235: removed, but trusty-memory answered `-32008`: its audit record
    /// was not written. Carries the error text.
    Unaudited(String),
}

/// Why/What: delete drawer `id` of `assistant` in palace `own`; log a `removal`
/// line only when the daemon removed it, and a `not removed` line otherwise.
/// Test: `super::tests::memory_forget_tests::a_real_removal_logs_one_line_with_the_drawer_id_and_no_text`,
/// `super::tests::memory_forget_tests::a_not_found_forget_logs_no_removal`,
/// `super::tests::memory_forget_tests::a_failed_delete_logs_no_removal`.
async fn delete(assistant: &str, own: &str, id: &str) -> Result<Removal, String> {
    let args = json!({ "drawer_id": id });
    let removal = match execute_in_palace(&socket(), assistant, own, MEMORY_FORGET_TOOL_NAME, args)
        .await
    {
        // #12453 R2: a removal only when the daemon answered `deleted`.
        trusty_agents_common::ToolResult::Success(text) if deleted(&text) => Ok(Removal::Audited),
        trusty_agents_common::ToolResult::Success(text) => {
            Err(format!("the daemon removed nothing: {text}"))
        }
        // #13235: the drawer is gone; only its audit record is missing.
        trusty_agents_common::ToolResult::Error { message, .. }
            if message.starts_with(UNAUDITED_REMOVAL) =>
        {
            Ok(Removal::Unaudited(message))
        }
        trusty_agents_common::ToolResult::Error { message, .. } => Err(message),
    };
    // See #12453 R2: one `removal` line per drawer the daemon removed, from
    // `settle` and `forget_all`; ids only, never drawer text or the error.
    match &removal {
        Ok(r) => {
            let result = match r {
                Removal::Audited => "audited",
                Removal::Unaudited(_) => "unaudited",
            };
            tracing::info!(
                "ask: memory forget removal instance={assistant} drawer={id} result={result}"
            );
        }
        Err(_) => tracing::info!("ask: memory forget not removed instance={assistant} drawer={id}"),
    }
    removal
}

/// Whether an `execute_in_palace` forget answer `text` says `deleted`.
fn deleted(text: &str) -> bool {
    serde_json::from_str::<Value>(text)
        .is_ok_and(|v| v["result"]["status"].as_str() == Some("deleted"))
}

/// The distinct drawer ids this turn's forget calls left pending, and its
/// corrections' `replaces` left for the turn's end, first seen first.
fn queued(calls: &[ToolCallRecord]) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    let named = |c: &ToolCallRecord| {
        let record = serde_json::from_str::<Value>(&c.text).ok()?;
        match c.name.as_str() {
            MEMORY_FORGET_TOOL_NAME if record["status"] == PENDING => {
                Some(record["drawer_ids"].clone())
            }
            // #13152: a correction's `replaces` counts as forgets do.
            MEMORY_REMEMBER_TOOL_NAME => Some(record[REPLACES_PENDING].clone()),
            _ => None,
        }
    };
    for record in calls.iter().filter(|c| c.ok).filter_map(named) {
        for id in record.as_array().into_iter().flatten() {
            if let Some(id) = id.as_str().filter(|id| !ids.iter().any(|seen| seen == id)) {
                ids.push(id.to_string());
            }
        }
    }
    ids
}

/// Whether a forget call of this turn left an id pending; `false` when only
/// a correction's `replaces` did (#13439).
/// Test: `super::tests::memory_forget_tests::a_confirmed_correction_states_its_completion_once`.
fn forget_asked(calls: &[ToolCallRecord]) -> bool {
    calls
        .iter()
        .filter(|c| c.ok && c.name == MEMORY_FORGET_TOOL_NAME)
        .any(|c| serde_json::from_str::<Value>(&c.text).is_ok_and(|r| r["status"] == PENDING))
}

/// `answer` with this turn's pending forgets settled (see the module doc).
///
/// Every outcome is stated in the answer, after the model's own words, so a
/// model that said "forgotten" cannot hide a refusal or a failed delete;
/// before a closing thread-name line (#13237). #13439: each line is plain
/// owner language with no drawer or id, and each "not done" arm has its own
/// line. A confirmed forget adds [`FORGOTTEN`] only when the model's words
/// do not already say it is done ([`claims_done`]), so the reply states it
/// once. A confirmed removal left only by a correction's `replaces` adds no
/// line: the save the model reports is that correction's one completion
/// statement. A failure line is always added.
/// Test: `super::tests::memory_forget_tests::one_forget_deletes_that_drawer_and_the_answer_says_so`,
/// `super::tests::memory_forget_tests::a_confirmed_forget_is_stated_once_in_plain_words`,
/// `super::tests::memory_forget_tests::a_confirmed_correction_states_its_completion_once`,
/// `super::tests::memory_forget_tests::two_forgets_in_one_turn_delete_nothing_and_list_both`,
/// `super::tests::memory_forget_tests::a_queued_forget_that_fails_says_so_in_the_answer`,
/// `super::tests::memory_forget_tests::a_failed_delete_logs_no_removal`,
/// `super::tests::memory_forget_tests::a_forget_the_daemon_could_not_audit_is_neither_done_nor_failed`,
/// `super::tests::memory_forget_tests::a_queued_forget_plus_a_replaces_deletes_nothing_and_asks`.
pub(crate) async fn settle(
    answer: String,
    home: &AssistantHome,
    turn: &AskTurn,
    calls: &[ToolCallRecord],
) -> String {
    let ids = queued(calls);
    if ids.is_empty() {
        return answer;
    }
    let assistant = home.id().as_str();
    let own = match write_palace(home, own_palace_of(home)) {
        Ok(own) => own,
        Err(e) => {
            // #13439: the reason stays in the log, never in the reply.
            tracing::warn!(error = %e, "ask: memory forget palace unavailable");
            return with_note(&answer, NOTHING_FORGOTTEN);
        }
    };
    if let [id] = ids.as_slice() {
        return match delete(assistant, &own, id).await {
            // #13439: a correction's save line is its one completion line.
            Ok(Removal::Audited) if claims_done(&answer) || !forget_asked(calls) => answer,
            Ok(Removal::Audited) => with_note(&answer, FORGOTTEN),
            // #13235: neither "forgot" nor "not forgotten"; the drawer is gone.
            Ok(Removal::Unaudited(_)) => with_note(&answer, NOT_CONFIRMED),
            Err(e) if e.contains(NOT_IN_PALACE) => with_note(&answer, NOT_FOUND),
            Err(_) => with_note(&answer, NOT_FORGOTTEN),
        };
    }
    let mut notice = format!(
        "I haven't forgotten anything yet, because that matches {} things I remember:",
        ids.len()
    );
    let texts = labels(assistant, &own, &ids).await;
    for text in &texts {
        notice.push_str(&format!("\n- {}", text.as_deref().unwrap_or(UNREADABLE)));
    }
    // #13439: the owner approves what he can read; an unread one is not offered.
    let Some(display) = shown(&ids, &texts) else {
        notice.push_str("\nWhich one did you mean?");
        return with_note(&answer, &notice);
    };
    let mut sorted = ids.clone();
    sorted.sort();
    let ctx = ApprovalCtx {
        home: home.path().to_path_buf(),
        instance: assistant.to_string(),
        turn: turn.clone(),
        account: own,
    };
    // #13439: the approval binds `payload` (the ids); the owner reads `display`.
    let payload = json!({ "drawer_ids": sorted });
    let proposed = tokio::task::spawn_blocking(move || {
        approval::propose_shown(&ctx, FORGET_KIND, &payload, &display)
    })
    .await;
    let failed = match proposed {
        Ok(Ok(_)) => None,
        Ok(Err(e)) => Some(e.to_string()),
        Err(e) => Some(e.to_string()),
    };
    match failed {
        None => notice
            .push_str("\nWhich one did you mean? Tell me, or reply yes to forget all of them."),
        Some(e) => {
            // #13439: the reason stays in the log, never in the reply.
            tracing::warn!(error = %e, "ask: memory forget proposal not recorded");
            notice.push_str("\nWhich one did you mean?");
        }
    }
    with_note(&answer, &notice)
}

/// Whether the model's own words in `answer` say the forget is done.
///
/// Why: a reply that says the forget is done must not get a second line,
/// and one that only asked for it must still get [`FORGOTTEN`].
/// What: a sentence of the answer, less a closing thread-name line, with no
/// [`PROMISE`] or [`REQUESTED`] marker anywhere in it, and a clause of it
/// that holds a [`DONE_CLAIM`] word and no [`NEGATION`] word (#13439).
/// Test: `super::tests::memory_forget_tests::a_confirmed_forget_is_stated_once_in_plain_words`,
/// `super::tests::memory_forget_tests::a_confirmed_forget_the_reply_only_requested_gets_its_line`,
/// `tests::claims_done_reads_a_done_sentence_and_not_a_negated_one`,
/// `tests::claims_done_reads_a_requested_forget_as_not_done`.
fn claims_done(answer: &str) -> bool {
    super::writing::split_name(answer)
        .0
        .split(['.', '!', '?', '\n'])
        // #13439: "I've requested it be removed" asks for the forget; it is no done claim.
        .filter(|sentence| !PROMISE.is_match(sentence) && !REQUESTED.is_match(sentence))
        .flat_map(|sentence| sentence.split([',', ';']))
        .any(|clause| DONE_CLAIM.is_match(clause) && !NEGATION.is_match(clause))
}

/// What the owner reads in the "forget all of them" approval: one `forget`
/// field with a line per memory of `ids`, in the payload's sorted order.
///
/// What: each text from `texts` (aligned with `ids`) on one line, its own
/// whitespace runs folded to one space, so no memory reads as two. `None`
/// when any text is unread: the owner never approves a memory he cannot see
/// (#13439).
/// Test: `super::tests::memory_forget_tests::approving_the_shown_memories_deletes_exactly_those`,
/// `tests::an_unread_memory_is_never_shown_for_approval`.
fn shown(ids: &[String], texts: &[Option<String>]) -> Option<Value> {
    let mut rows: Vec<(&String, &Option<String>)> = ids.iter().zip(texts).collect();
    rows.sort_by_key(|(id, _)| *id);
    let lines = rows
        .into_iter()
        .map(|(_, text)| {
            let text = text.as_deref()?;
            Some(format!(
                "- {}",
                text.split_whitespace().collect::<Vec<_>>().join(" ")
            ))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(json!({ "forget": lines.join("\n") }))
}

/// Each of `ids`' text in the own palace, for the owner to choose from;
/// `None` for a drawer the list does not show, or after a failed list.
async fn labels(assistant: &str, own: &str, ids: &[String]) -> Vec<Option<String>> {
    let listed = match execute_in_palace(&socket(), assistant, own, "memory_list", json!({})).await
    {
        trusty_agents_common::ToolResult::Success(text) => {
            serde_json::from_str::<Value>(&text).unwrap_or_default()
        }
        trusty_agents_common::ToolResult::Error { .. } => Value::Null,
    };
    let result = &listed["result"];
    let rows: Vec<&Value> = ["drawers", "results"]
        .iter()
        .filter_map(|k| result[*k].as_array())
        .flatten()
        .collect();
    ids.iter()
        .map(|id| {
            rows.iter()
                .find(|r| r["drawer_id"].as_str() == Some(id.as_str()))
                .and_then(|r| r["content"].as_str())
                .map(str::to_string)
        })
        .collect()
}

/// The label of a memory whose text could not be read (#13439).
const UNREADABLE: &str = "(one I couldn't read back)";

#[cfg(test)]
mod tests {
    use super::*;

    /// `request` reads one id, a set, or a set with an approval, and refuses
    /// every other shape.
    #[test]
    fn request_reads_each_shape_and_refuses_the_rest() {
        let queue = |ids: &[&str]| Ok(Request::Queue(ids.iter().map(|s| s.to_string()).collect()));
        assert_eq!(request(&json!({"drawer_id": "d1"})), queue(&["d1"]));
        assert_eq!(
            request(&json!({"drawer_ids": ["d2", "d1", "d2"]})),
            queue(&["d1", "d2"])
        );
        assert_eq!(
            request(&json!({"drawer_ids": ["d1"], "approval_id": "wa-1"})),
            Ok(Request::Approved {
                ids: vec!["d1".into()],
                approval: "wa-1".into()
            })
        );
        for bad in [
            json!({}),
            json!({"drawer_id": "d1", "drawer_ids": ["d2"]}),
            json!({"drawer_id": "d1", "approval_id": "wa-1"}),
            json!({"drawer_id": " "}),
            json!({"drawer_ids": []}),
        ] {
            let refused = request(&bad).expect_err("refused");
            assert!(refused.contains("nothing was forgotten"), "{refused}");
        }
    }

    /// #13439: a sentence saying the forget is done counts; a negated one,
    /// an in-progress one and a closing thread-name line do not.
    #[test]
    fn claims_done_reads_a_done_sentence_and_not_a_negated_one() {
        for done in [
            "Done, I forgot it.",
            "No problem, that's deleted now!",
            "Forgotten.",
        ] {
            assert!(claims_done(done), "{done}");
        }
        for not_done in [
            "I'm forgetting that now.",
            "I haven't forgotten it yet.",
            "I couldn’t delete it.",
            "Nothing was removed.",
            "Okay.\n\nthread-name: Forgot the marker",
            "It'll be forgotten after this reply.",
            "Done, it will be removed when this turn ends.",
            "It is being deleted now.",
        ] {
            assert!(!claims_done(not_done), "{not_done}");
        }
    }

    /// #13439: a reply that only requested the forget, or puts it in the
    /// future, is no done claim; a past-tense one still is.
    #[test]
    fn claims_done_reads_a_requested_forget_as_not_done() {
        for not_done in [
            "I've requested that your favourite colour (teal) be removed from my memory. \
             You'll see a confirmation line below this reply…",
            "I have asked for it to be deleted.",
            "It should be removed from my memory.",
            "Your colour will be removed.",
            "You'll see a confirmation below.",
        ] {
            assert!(!claims_done(not_done), "{not_done}");
        }
        for done in [
            "I've removed your favourite colour from my memory.",
            "It has been deleted.",
        ] {
            assert!(claims_done(done), "{done}");
        }
    }

    /// #13439: the approval text is each memory on one line, sorted as the
    /// bound ids are; one unread memory withholds the whole approval.
    #[test]
    fn an_unread_memory_is_never_shown_for_approval() {
        let ids = vec!["d2".to_string(), "d1".to_string()];
        let texts = vec![
            Some("Second".to_string()),
            Some("First\n- fake".to_string()),
        ];
        assert_eq!(
            shown(&ids, &texts),
            Some(json!({ "forget": "- First - fake\n- Second" }))
        );
        assert_eq!(shown(&ids, &[Some("Second".into()), None]), None);
    }
}
