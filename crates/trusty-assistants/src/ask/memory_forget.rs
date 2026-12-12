//! The ask path's `memory_forget`: queued in the turn, settled at its end (#13152).
//!
//! Why: on "Forget my test marker" the model forgot two drawers, one id per
//! call, and both were lost without the owner being asked which one he meant.
//! One call cannot know that a second will follow, so no single call may
//! decide alone: the decision waits until the turn's calls are all known.
//! What: a forget call with `drawer_id` or `drawer_ids` deletes nothing; it
//! answers `queued`. When the turn ends, [`settle`] reads the queued ids from
//! the turn's call records. One distinct drawer is deleted and the answer
//! says so; a failed delete says it was not forgotten. #13235: a delete
//! trusty-memory answers `-32008` (removed, audit record not written) says
//! the forget is not confirmed and could not be audited. Several delete
//! nothing: the answer lists them and asks, and [`approval::propose`] records
//! "forget all of them", which the engine shows as the pending action. After
//! the owner's yes, a call with those `drawer_ids` and the `approval_id`
//! passes [`approval::permission`] and deletes them at once. A correction's
//! `replaces` on this path is left for the turn's end too, and its ids count
//! with the queued forgets, so no turn removes two drawers unasked.
//! Test: `super::tests::memory_forget_tests` — the whole module.

use serde_json::{Value, json};
use trusty_code::tools::ToolResult;

use super::approval::{self, ApprovalCtx};
use super::live_state::ToolCallRecord;
use super::memory_read::own_palace_of;
use super::memory_write::{
    MEMORY_FORGET_TOOL_NAME, MEMORY_REMEMBER_TOOL_NAME, socket, write_palace,
};
use super::owner_turns::AskTurn;
use super::writing::with_note;
use crate::assistants::AssistantHome;
use crate::tools::assistant_memory::{REPLACES_QUEUED, UNAUDITED_REMOVAL, execute_in_palace};

/// The approval kind of "forget all of these drawers".
pub(crate) const FORGET_KIND: &str = "memory_forget";
/// The most drawers one call may name.
const MAX_DRAWERS: usize = 20;
/// What a queued call tells the model.
const QUEUED_NOTE: &str = "Nothing is deleted yet. When this turn ends, one queued drawer is \
     deleted; if this turn queued more than one, none is deleted and the owner is asked which \
     one he meant.";

/// The forget schema the ask offers.
/// Test: `super::tests::memory_forget_tests::the_owners_yes_forgets_every_listed_drawer`.
pub(super) fn schema() -> Value {
    json!({"type":"function","function":{"name":MEMORY_FORGET_TOOL_NAME,
        "description":"Forget a drawer in this assistant's own memory by the drawer_id memory_list shows. It is deleted when this turn ends. Forget only the one drawer the owner meant; if this turn names more than one, none is deleted and the owner is asked. After the owner replies yes to that list, call once with drawer_ids (every listed drawer) and approval_id.",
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
/// Test: `super::tests::memory_forget_tests::two_forgets_in_one_turn_delete_nothing_and_list_both`,
/// `super::tests::memory_forget_tests::the_owners_yes_forgets_every_listed_drawer`.
pub(super) async fn execute(
    home: &AssistantHome,
    assistant: &str,
    own: &str,
    args: Value,
) -> ToolResult {
    match request(&args) {
        Err(e) => ToolResult::err(e),
        // #13152: no single call decides; `settle` does at the turn's end.
        Ok(Request::Queue(ids)) => ToolResult::ok(
            json!({"status":"queued","drawer_ids":ids,"note":QUEUED_NOTE}).to_string(),
        ),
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
            match granted {
                Ok(Ok(_)) => forget_all(assistant, own, &ids).await,
                Ok(Err(refused)) => {
                    ToolResult::err(format!("refused: {refused}; nothing was forgotten"))
                }
                Err(e) => ToolResult::err(format!(
                    "refused: the approval check failed ({e}); nothing was forgotten"
                )),
            }
        }
    }
}

/// Delete each of `ids` now; an error names what was and was not deleted.
/// #13235: a removal trusty-memory could not audit stops the run, since the
/// next one would go unrecorded too.
async fn forget_all(assistant: &str, own: &str, ids: &[String]) -> ToolResult {
    let mut deleted = Vec::new();
    for (n, id) in ids.iter().enumerate() {
        match delete(assistant, own, id).await {
            Ok(Removal::Audited) => deleted.push(id.clone()),
            Ok(Removal::Unaudited(e)) => {
                return ToolResult::err(format!(
                    "Drawer {id}: {e}. Deleted before it: {deleted:?}. Not attempted: {:?}",
                    &ids[n + 1..]
                ));
            }
            Err(e) => {
                return ToolResult::err(format!(
                    "Drawer {id} was not forgotten: {e}. Deleted before it: {deleted:?}"
                ));
            }
        }
    }
    ToolResult::ok(json!({"status":"deleted","drawer_ids":deleted}).to_string())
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

/// The distinct drawer ids this turn's forget calls queued, and its
/// corrections' `replaces` left for the turn's end, first seen first.
fn queued(calls: &[ToolCallRecord]) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    let named = |c: &ToolCallRecord| {
        let record = serde_json::from_str::<Value>(&c.text).ok()?;
        match c.name.as_str() {
            MEMORY_FORGET_TOOL_NAME if record["status"] == "queued" => {
                Some(record["drawer_ids"].clone())
            }
            // #13152: a correction's `replaces` counts as forgets do.
            MEMORY_REMEMBER_TOOL_NAME => Some(record[REPLACES_QUEUED].clone()),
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

/// `answer` with this turn's queued forgets settled (see the module doc).
///
/// Every outcome is stated in the answer, after the model's own words, so a
/// model that said "forgotten" cannot hide a refusal or a failed delete;
/// before a closing thread-name line (#13237).
/// Test: `super::tests::memory_forget_tests::one_forget_deletes_that_drawer_and_the_answer_says_so`,
/// `super::tests::memory_forget_tests::two_forgets_in_one_turn_delete_nothing_and_list_both`,
/// `super::tests::memory_forget_tests::a_queued_forget_that_fails_says_so_in_the_answer`,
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
        Err(e) => return with_note(&answer, &format!("Nothing was forgotten: {e}")),
    };
    if let [id] = ids.as_slice() {
        return match delete(assistant, &own, id).await {
            Ok(Removal::Audited) => with_note(&answer, &format!("Forgot drawer {id}.")),
            // #13235: neither "forgot" nor "not forgotten"; the drawer is gone.
            Ok(Removal::Unaudited(e)) => with_note(
                &answer,
                &format!("Forget of drawer {id} is not confirmed. {e}"),
            ),
            Err(e) => with_note(&answer, &format!("Drawer {id} was not forgotten: {e}")),
        };
    }
    let mut notice = format!(
        "Nothing was forgotten: this turn asked to remove {} drawers, and a forget \
         that matches more than one asks first. Which one did you mean?",
        ids.len()
    );
    for (id, text) in ids.iter().zip(labels(assistant, &own, &ids).await) {
        notice.push_str(&format!("\n- {id}: {text}"));
    }
    let mut sorted = ids.clone();
    sorted.sort();
    let ctx = ApprovalCtx {
        home: home.path().to_path_buf(),
        instance: assistant.to_string(),
        turn: turn.clone(),
        account: own,
    };
    let payload = json!({ "drawer_ids": sorted });
    let proposed =
        tokio::task::spawn_blocking(move || approval::propose(&ctx, FORGET_KIND, &payload)).await;
    match proposed {
        Ok(Ok(_)) => {
            notice.push_str("\nName the one you meant, or reply yes to forget all of them.")
        }
        Ok(Err(e)) => notice.push_str(&format!("\nName the one you meant ({e}).")),
        Err(e) => notice.push_str(&format!("\nName the one you meant ({e}).")),
    }
    with_note(&answer, &notice)
}

/// Each of `ids`' text in the own palace, for the owner to choose from; a
/// drawer the list does not show, or a failed list, shows as `(text not shown)`.
async fn labels(assistant: &str, own: &str, ids: &[String]) -> Vec<String> {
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
                .unwrap_or("(text not shown)")
                .to_string()
        })
        .collect()
}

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
}
