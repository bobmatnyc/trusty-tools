//! Archive only. The wrapper checks provider evidence before proposing and
//! rechecks it at approval. Never take a label, action or account from chat.
//!
//! #13772: what the owner sees of a proposal (the pending answer, the
//! `ta approve` review and the Touch ID text) is built here from the sender
//! and subject code read from each message ([`FactsCheck::shown`]).
//! Test: `crate::ask::tests::gmail_archive_tests` — the whole module.
use std::sync::Arc;

use crate::ask::archive_eligibility::{FactsCheck, Shown};
use crate::ask::gw_backend::{AccountSource, accepted, account_refusal, user_client};
use crate::ask::tools::approved_write::StoredAction;
use crate::assistants::AssistantHome;
use crate::handoff::approval_gate::shown;
use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolResult};
use trusty_gworkspace::api::client::BaseClient;
use trusty_gworkspace::api::services::gmail::messages::{
    get_gmail_message_content, modify_gmail_messages,
};

pub const NAME: &str = "gmail_archive";

/// The two Gmail calls an archive makes, the seam the tests replace.
#[async_trait]
pub trait ArchiveApi: Send + Sync {
    /// `modify_gmail_messages` with `request`; `Err` when no answer came.
    async fn modify(&self, request: Value) -> Result<Value, String>;
    /// `get_gmail_message_content` with `request`; `Err` when no answer came.
    async fn read(&self, request: Value) -> Result<Value, String>;
}

#[async_trait]
impl ArchiveApi for BaseClient {
    async fn modify(&self, request: Value) -> Result<Value, String> {
        modify_gmail_messages(self, request)
            .await
            .map_err(|e| e.to_string())
    }
    async fn read(&self, request: Value) -> Result<Value, String> {
        get_gmail_message_content(self, request)
            .await
            .map_err(|e| e.to_string())
    }
}

/// Opens one [`ArchiveApi`] per run, or `None` when Gmail is unavailable.
pub type Connect = dyn Fn() -> Option<Arc<dyn ArchiveApi>> + Send + Sync;

/// The `gmail_archive` tool: the bound account and a way to reach Gmail.
pub struct Archive {
    accounts: AccountSource,
    connect: Box<Connect>,
}

impl Archive {
    /// The live tool for `home`: its bound account and the user token store.
    pub fn live(home: &AssistantHome) -> Self {
        Self::new(AccountSource::for_home(home), Box::new(live_client))
    }

    /// A tool over `accounts` reaching Gmail through `connect` (the seam).
    pub fn new(accounts: AccountSource, connect: Box<Connect>) -> Self {
        Self { accounts, connect }
    }
}

/// The user token store's client, or `None`.
fn live_client() -> Option<Arc<dyn ArchiveApi>> {
    user_client()
        .ok()
        .map(|client| Arc::new(client) as Arc<dyn ArchiveApi>)
}

pub fn valid(args: &Value) -> bool {
    args.as_object().is_some_and(|o| o.len() == 1)
        && args["message_ids"].as_array().is_some_and(|ids| {
            let mut seen = std::collections::HashSet::new();
            (1..=25).contains(&ids.len())
                && ids.iter().all(|v| {
                    v.as_str().is_some_and(|id| {
                        (1..=64).contains(&id.len())
                            && id.bytes().all(|b| b.is_ascii_hexdigit())
                            && seen.insert(id)
                    })
                })
        })
}

fn request(account: &str, args: &Value) -> Value {
    json!({"account":account,"message_ids":args["message_ids"],"remove_label_ids":["INBOX"]})
}

fn archived(body: &Value, id: &Value) -> bool {
    body.get("id") == Some(id)
        && body["labelIds"].as_array().is_some_and(|labels| {
            labels.iter().all(|v| {
                v.as_str()
                    .is_some_and(|s| !matches!(s, "INBOX" | "TRASH" | "SPAM"))
            })
        })
}

/// Each id `action` names, with the sender and subject recorded for it.
fn listed(action: &StoredAction) -> Vec<(String, Option<Shown>)> {
    let check: Option<&FactsCheck> = action.facts_check.as_ref();
    action.args["message_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|id| {
            let found = check.and_then(|c| c.shown.get(id)).cloned();
            (id.to_string(), found)
        })
        .collect()
}

/// `text` quoted and escaped for a terminal; `(none)` when empty.
fn quoted(text: &str) -> String {
    if text.is_empty() {
        return "(none)".to_string();
    }
    // #13772: quoting escapes `"`, so a subject cannot fake a second entry.
    shown(&format!("{text:?}"))
}

/// The most shown characters of a sender or subject in the Touch ID line.
const DIALOG_FIELD_CHARS: usize = 40;

/// `text` as [`quoted`], cut after [`DIALOG_FIELD_CHARS`] shown characters
/// with an ellipsis before the closing quote; an escape is never split.
// #13772 (Architect ruling): the 120-character dialog must show every field.
fn capped(text: &str) -> String {
    if text.is_empty() {
        return "(none)".to_string();
    }
    let (mut out, mut width) = (String::new(), 0usize);
    for c in text.chars() {
        let piece = shown(&c.escape_debug().to_string());
        let len = piece.chars().count();
        if width + len > DIALOG_FIELD_CHARS {
            return format!("\"{out}\u{2026}\"");
        }
        out.push_str(&piece);
        width += len;
    }
    format!("\"{out}\"")
}

/// One message as the owner reads it: sender and subject, each shown by
/// `show`, or a notice.
fn entry(id: &str, found: Option<&Shown>, show: fn(&str) -> String) -> String {
    match found {
        Some(s) => format!("from {} subject {}", show(&s.sender), show(&s.subject)),
        None => format!("{} (sender and subject not recorded)", shown(id)),
    }
}

/// The one line the Touch ID prompt shows for an archive `action`.
///
/// Why: #13772 — the owner approves what this line names, so it names each
/// message by the sender and subject code read, never by hex id alone, and
/// both fit the dialog's 120 characters.
/// What: `Archive 1 message: from "<sender>" subject "<subject>"`, or for
/// several `Archive <n> messages: 1) from ... ; 2) ...` in the order of the
/// stored ids. Each value is quoted, escaped and cut at
/// [`DIALOG_FIELD_CHARS`] ([`capped`]), so it stays one line; the review and
/// the pending answer keep the whole text.
/// Test: `crate::ask::tests::gmail_archive_tests::the_proposal_and_touch_id_text_show_each_sender_and_subject`,
/// `crate::ask::tests::gmail_archive_tests::a_long_sender_is_capped_so_the_touch_id_dialog_shows_the_subject`.
pub(crate) fn request_line(action: &StoredAction) -> String {
    let items = listed(action);
    if let [(id, found)] = items.as_slice() {
        return format!("Archive 1 message: {}", entry(id, found.as_ref(), capped));
    }
    let shown: Vec<String> = items
        .iter()
        .enumerate()
        .map(|(i, (id, found))| format!("{}) {}", i + 1, entry(id, found.as_ref(), capped)))
        .collect();
    format!("Archive {} messages: {}", items.len(), shown.join("; "))
}

/// The `messages:` block `ta approve` prints for an archive `action`; empty
/// for any other tool.
/// Test: `crate::ask::tests::gmail_archive_tests::the_proposal_and_touch_id_text_show_each_sender_and_subject`.
pub(crate) fn review_lines(action: &StoredAction) -> String {
    if action.tool != NAME {
        return String::new();
    }
    let lines: Vec<String> = listed(action)
        .iter()
        .enumerate()
        .map(|(i, (id, found))| {
            format!(
                "  {}) id {}: {}",
                i + 1,
                shown(id),
                entry(id, found.as_ref(), quoted)
            )
        })
        .collect();
    format!("messages (remove INBOX only):\n{}\n", lines.join("\n"))
}

/// The `messages` of the pending answer: each id with its code-read sender
/// and subject, `null` when none was recorded.
/// Test: `crate::ask::tests::gmail_archive_tests::the_proposal_and_touch_id_text_show_each_sender_and_subject`.
pub(crate) fn proposal_messages(action: &StoredAction) -> Value {
    let rows: Vec<Value> = listed(action)
        .into_iter()
        .map(|(id, found)| {
            let (from, subject) = match found {
                Some(s) => (json!(s.sender), json!(s.subject)),
                None => (Value::Null, Value::Null),
            };
            json!({"id": id, "from": from, "subject": subject})
        })
        .collect();
    Value::Array(rows)
}

#[async_trait]
impl ToolExecutor for Archive {
    fn name(&self) -> &str {
        NAME
    }
    fn schema(&self) -> Value {
        // #13772: the description states the rule `selection_refusal` enforces.
        json!({"type":"function","function":{"name":NAME,
            "description":"Propose archiving Gmail messages in the bound account for the owner's review. Several messages share one proposal only when each is archive-eligible. Mail whose action or importance is unknown is proposed one message at a time, as a manual review. Cut-off, important and action mail is refused. Removes only INBOX after owner Touch ID approval. Never deletes. A pending proposal is not a completed archive.",
            "parameters":{"type":"object","additionalProperties":false,"required":["message_ids"],
            "properties":{"message_ids":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":25}}}}})
    }
    /// Why: #13772 — the one place an approved archive reaches Gmail.
    /// What: refuses an invalid selection or a call outside the approved
    /// run; resolves the bound account; sends one modify removing `INBOX`;
    /// refuses an unsent call, a failed call or a Gmail `{error}` body; then
    /// reads every message back. #13772: a read-back that fails answers
    /// `status: "verify_failed"` with the `verified` and `unverified` ids.
    /// Test: `crate::ask::tests::gmail_archive_tests::execute_refuses_outside_the_approved_run`,
    /// `crate::ask::tests::gmail_archive_tests::execute_reports_each_gmail_failure`,
    /// `crate::ask::tests::gmail_archive_tests::a_verify_failure_names_the_verified_and_unverified_ids`.
    async fn execute(&self, args: Value) -> ToolResult {
        if !valid(&args) || !crate::ask::bound_account::in_approved_scope() {
            return ToolResult::err("Archive needs an approved message selection.");
        }
        let account = match self.accounts.resolve().await {
            Ok(a) => a.identity,
            Err(e) => return account_refusal(NAME, &e),
        };
        let Some(gmail) = (self.connect)() else {
            return ToolResult::err("Gmail is unavailable. Nothing was archived.");
        };
        let Ok(response) = gmail.modify(request(&account, &args)).await else {
            return ToolResult::err("Archive outcome unknown. Check the inbox before retrying.");
        };
        if accepted(response).is_err() {
            return ToolResult::err("Gmail did not confirm the archive.");
        }
        let ids = args["message_ids"].as_array().cloned().unwrap_or_default();
        let (mut verified, mut unverified) = (Vec::new(), Vec::new());
        for id in &ids {
            let read = gmail.read(json!({"account":account,"message_id":id})).await;
            // #13772: every id is read back, so the answer names each one.
            if read.is_ok_and(|v| archived(&v, id)) {
                verified.push(id.clone());
            } else {
                unverified.push(id.clone());
            }
        }
        if !unverified.is_empty() {
            return ToolResult::err(
                json!({"status":"verify_failed","verified":verified,"unverified":unverified,
                    "note":"Gmail accepted the archive, but the unverified messages did not read back as archived. Check the inbox before retrying."})
                .to_string(),
            );
        }
        ToolResult::ok(json!({"status":"archived","count":ids.len(),"message_ids":ids}).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn archive_only_removes_inbox() {
        let args = json!({"message_ids":["abc","def"]});
        assert!(valid(&args));
        assert_eq!(
            request("a", &args),
            json!({"account":"a","message_ids":["abc","def"],"remove_label_ids":["INBOX"]})
        );
        for bad in [
            json!({"message_ids":[]}),
            json!({"message_ids":["abc","abc"]}),
            json!({"message_ids":["../"]}),
            json!({"message_ids":["abc"],"add_label_ids":["TRASH"]}),
            json!({"message_ids":["abc"],"account":"b"}),
            json!({"message_ids":[1]}),
        ] {
            assert!(!valid(&bad));
        }
    }
    #[test]
    fn verify_labels_and_identity() {
        let id = json!("abc");
        assert!(archived(&json!({"id":"abc","labelIds":["UNREAD"]}), &id));
        for bad in [
            json!({"id":"def","labelIds":[]}),
            json!({"id":"abc"}),
            json!({"id":"abc","labelIds":["TRASH"]}),
            json!({"id":"abc","labelIds":["INBOX"]}),
        ] {
            assert!(!archived(&bad, &id));
        }
    }
}
