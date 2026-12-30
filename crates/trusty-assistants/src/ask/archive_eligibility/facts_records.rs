//! The production [`MessageFactsSource`]: facts read from the mail provider
//! as the authorized account, recorded under that account and a digest of
//! the current preview (#13772).
//!
//! Why: #13772 facts-builder slice — facts are never reused across accounts,
//! a changed preview forces a recheck, and stale or mismatched evidence gives
//! Review, never Archive.
//! What: [`ProviderFacts`] resolves the bound account on every call
//! ([`forced_account`]), reads the message through a [`MailReader`] as that
//! account, and keys its record on [`RecordKey`] (account, message id,
//! [`preview_digest`]). A record is used only when [`check_record`] passes;
//! otherwise the facts are rebuilt from the read just made. A failed account
//! resolution or read gives no facts, so Review. [`GworkspaceReader`] reads
//! through the loaded gworkspace `get_gmail_message_content` tool, from a
//! private registry the model never sees.
//! Test: `crate::ask::tests::provider_facts_tests` — the whole module.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::mcp::composed_name;
use trusty_code::tools::{ToolRegistry, ToolResult};

use super::provider_facts::{
    BuiltFacts, ProviderMessage, build_facts, parse_gmail_message, preview_digest, shown_of,
};
use super::{
    Decision, Evaluated, FactsCheck, MessageFacts, MessageFactsSource, Preview, SharedFacts,
    archive_eligibility, archive_path, change_refusal, is_archive_or_label, message_ids,
    no_code_facts, selection_refusal, transaction_refusal,
};
use crate::ask::bound_account::forced_account;
use crate::ask::gw_backend::GWORKSPACE_PROVIDER;
use crate::ask::gw_scope::SharedBinding;
use crate::ask::mail::GWORKSPACE_SERVER;

/// The gworkspace tool that reads one message with labels and headers.
pub const READ_MESSAGE_TOOL: &str = "get_gmail_message_content";
/// How long a record stays usable before it is stale.
pub const RECORD_MAX_AGE: Duration = Duration::from_secs(300);

/// Reads one message from the mail provider as `account`.
#[async_trait]
pub trait MailReader: Send + Sync {
    /// The provider data of message `id` in `account`, or an error text.
    async fn read(&self, account: &str, id: &str) -> Result<ProviderMessage, String>;
}

/// What a record is filed under: facts never cross any of the three.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RecordKey {
    pub account: String,
    pub message_id: String,
    pub preview_digest: String,
}

/// Facts built for one key, with when they were built.
#[derive(Debug, Clone)]
pub struct Record {
    pub key: RecordKey,
    pub built: BuiltFacts,
    pub built_at: Instant,
}

/// The facts of `record` when it was built for `current` and is younger
/// than `max_age` at `now`, else `Review` with the reason.
///
/// Why: #13772 — mismatched or stale evidence never archives.
/// Test: `crate::ask::tests::provider_facts_tests::a_stale_or_mismatched_record_gives_review`.
pub fn check_record(
    record: &Record,
    current: &RecordKey,
    now: Instant,
    max_age: Duration,
) -> Result<MessageFacts, Decision> {
    if record.key.account != current.account {
        return Err(Decision::Review("the facts were built for another account"));
    }
    if record.key.message_id != current.message_id {
        return Err(Decision::Review("the facts were built for another message"));
    }
    if record.key.preview_digest != current.preview_digest {
        return Err(Decision::Review(
            "the message changed since its facts were built",
        ));
    }
    if now.saturating_duration_since(record.built_at) > max_age {
        return Err(Decision::Review("the facts are stale"));
    }
    Ok(record.built.facts.clone())
}

/// Code facts read from the provider as the assistant's bound account.
pub struct ProviderFacts {
    binding: SharedBinding,
    assistant: String,
    reader: Arc<dyn MailReader>,
    records: Mutex<HashMap<(String, String), Record>>,
    max_age: Duration,
}

impl ProviderFacts {
    /// A source for `assistant`'s bound account, reading through `reader`.
    pub fn new(binding: SharedBinding, assistant: &str, reader: Arc<dyn MailReader>) -> Self {
        Self {
            binding,
            assistant: assistant.to_string(),
            reader,
            records: Mutex::new(HashMap::new()),
            max_age: RECORD_MAX_AGE,
        }
    }

    /// The record held for message `id` in `account`, if any.
    pub fn record(&self, account: &str, id: &str) -> Option<Record> {
        let records = self.records.lock().unwrap_or_else(|e| e.into_inner());
        records.get(&(account.to_string(), id.to_string())).cloned()
    }

    /// Files `record` in place of whatever `account` and `id` held.
    pub fn insert_record(&self, record: Record) {
        let slot = (record.key.account.clone(), record.key.message_id.clone());
        let mut records = self.records.lock().unwrap_or_else(|e| e.into_inner());
        records.insert(slot, record);
    }
}

#[async_trait]
impl MessageFactsSource for ProviderFacts {
    /// Why: #13772 — the one production path from provider data to facts.
    /// What: resolves the account, reads the message, and reuses the held
    /// record only when [`check_record`] passes; any other record is
    /// replaced by facts built from this read (the recheck). No account or
    /// a failed read gives `None`, so Review; a held record is never used
    /// without a read that matches it.
    /// Test: `crate::ask::tests::provider_facts_tests::facts_and_decisions_never_cross_accounts`,
    /// `crate::ask::tests::provider_facts_tests::a_changed_preview_forces_a_recheck`.
    async fn facts(&self, id: &str) -> Option<MessageFacts> {
        self.facts_with_digest(id).await.map(|(facts, _)| facts)
    }

    /// [`Self::facts`] with the account and digest the facts rest on.
    async fn facts_with_digest(&self, id: &str) -> Option<(MessageFacts, Option<Evaluated>)> {
        let account = forced_account(&*self.binding, &self.assistant, GWORKSPACE_PROVIDER).ok()?;
        let msg = self.reader.read(&account, id).await.ok()?;
        let key = RecordKey {
            account: account.clone(),
            message_id: id.to_string(),
            preview_digest: preview_digest(&msg),
        };
        let evaluated = Evaluated {
            account: account.clone(),
            digest: key.preview_digest.clone(),
            shown: shown_of(&msg),
        };
        let now = Instant::now();
        if let Some(held) = self.record(&account, id)
            && let Ok(facts) = check_record(&held, &key, now, self.max_age)
        {
            return Some((facts, Some(evaluated)));
        }
        let built = build_facts(&msg);
        let facts = built.facts.clone();
        self.insert_record(Record {
            key,
            built,
            built_at: now,
        });
        Some((facts, Some(evaluated)))
    }
}

/// Reads messages through the loaded gworkspace read tool.
pub struct GworkspaceReader {
    inner: ToolRegistry,
}

impl GworkspaceReader {
    /// A reader over the `get_gmail_message_content` tool in `loaded`.
    pub fn from_loaded(loaded: &ToolRegistry) -> Self {
        Self {
            inner: loaded.gated(&[composed_name(GWORKSPACE_SERVER, READ_MESSAGE_TOOL)]),
        }
    }
}

#[async_trait]
impl MailReader for GworkspaceReader {
    async fn read(&self, account: &str, id: &str) -> Result<ProviderMessage, String> {
        let name = composed_name(GWORKSPACE_SERVER, READ_MESSAGE_TOOL);
        // #14446: the parser reads Gmail's own JSON, not the decoded text.
        let args = json!({ "account": account, "message_id": id, "raw": true });
        match self.inner.dispatch(&name, args).await {
            ToolResult::Success { text, .. } => serde_json::from_str::<Value>(&text)
                .ok()
                .as_ref()
                .and_then(parse_gmail_message)
                .ok_or_else(|| format!("`{READ_MESSAGE_TOOL}` gave no Gmail message")),
            ToolResult::Error { message, .. } => Err(message),
        }
    }
}

/// The facts source the ask wrapper uses: [`ProviderFacts`] over `loaded`
/// when `assistant` has a bound Google account, else [`no_code_facts`].
/// Test: `crate::ask::tests::provider_facts_tests::the_ask_path_uses_provider_facts_only_with_a_bound_account`.
pub fn facts_for(loaded: &ToolRegistry, binding: SharedBinding, assistant: &str) -> SharedFacts {
    if forced_account(&*binding, assistant, GWORKSPACE_PROVIDER).is_err() {
        return no_code_facts();
    }
    let reader = Arc::new(GworkspaceReader::from_loaded(loaded));
    Arc::new(ProviderFacts::new(binding, assistant, reader))
}

/// The refusal for an approved archive or label call whose messages are not
/// as they were at proposal, or `Ok` to run it.
///
/// Why: #13772 fix round — the owner approves a proposal, not a later
/// message; a message changed between proposal and run is rechecked.
/// What: a call that is not an archive or label call passes. Otherwise it
/// needs the proposal's `check`, a current account equal to its account, a
/// `reader`, and for every named message a re-read as that account whose
/// [`preview_digest`] equals the recorded one and whose rebuilt facts are
/// still eligible. #13772: a `gmail_archive` message must instead still be
/// in `INBOX`, carry the sender and subject recorded for the owner, and pass
/// [`selection_refusal`] with the rest of the selection, the rule its screen
/// used. A message whose transaction is now unresolved or unclear, and a call
/// `change_refusal` names (such as a move to trash), do not run. Anything
/// else is a JSON body with `status: "not_run"` and the message's
/// `decision: "review"` and reason.
/// Test: `crate::ask::tests::provider_facts_tests::a_message_changed_after_approval_does_not_run`,
/// `crate::ask::tests::provider_facts_tests::an_approved_run_with_no_recorded_check_or_reader_does_not_run`,
/// `crate::ask::tests::gmail_archive_tests::cut_off_important_and_action_mail_is_refused_on_both_paths`,
/// `crate::ask::tests::gmail_archive_tests::a_recorded_sender_or_subject_unlike_the_mailbox_does_not_run`.
pub async fn recheck_approved(
    tool: &str,
    args: &Value,
    check: Option<&FactsCheck>,
    account: Result<String, String>,
    reader: Option<&dyn MailReader>,
) -> Result<(), String> {
    if !is_archive_or_label(tool, args) {
        return Ok(());
    }
    let refuse = |id: &str, reason: &str| {
        json!({
            "status": "not_run",
            "tool": tool,
            "messages": [{ "id": id, "decision": "review", "reason": reason }],
            "note": "Nothing was archived or labelled. The message is not as it was when \
                     the owner approved; propose again after a new review.",
        })
        .to_string()
    };
    if let Some(reason) = change_refusal(args) {
        return Err(refuse("", reason));
    }
    let Some(check) = check else {
        return Err(refuse("", "no facts were recorded with the proposal"));
    };
    if account.as_deref() != Ok(check.account.as_str()) {
        return Err(refuse(
            "",
            "the account is not the one the proposal was checked for",
        ));
    }
    let Some(reader) = reader else {
        return Err(refuse(
            "",
            "the message could not be read again before the run",
        ));
    };
    let ids = message_ids(args);
    if ids.is_empty() || ids.len() != check.digests.len() {
        return Err(refuse(
            "",
            "the call does not name the messages that were checked",
        ));
    }
    let archive = tool == crate::ask::tools::gmail_archive::NAME;
    let mut paths = Vec::with_capacity(ids.len());
    for id in ids {
        let Some(was) = check.digests.get(&id) else {
            return Err(refuse(&id, "no facts were recorded for this message"));
        };
        let Ok(msg) = reader.read(&check.account, &id).await else {
            return Err(refuse(
                &id,
                "the message could not be read again before the run",
            ));
        };
        let facts = build_facts(&msg).facts;
        // #13772: before the digest, so the owner reads this reason for a
        // message that names a transaction since the proposal.
        if facts.preview == Preview::Complete
            && let Some(reason) = transaction_refusal(&facts)
        {
            return Err(refuse(&id, reason));
        }
        if preview_digest(&msg) != *was {
            return Err(refuse(&id, "the message changed since the proposal"));
        }
        if archive {
            // #13772: the owner approved this sender and subject; a stored
            // line naming others is not what he saw.
            if check.shown.get(&id) != Some(&shown_of(&msg)) {
                return Err(refuse(&id, "the sender or subject is not the one shown"));
            }
            if !msg.label_ids.iter().any(|label| label == "INBOX") {
                return Err(refuse(&id, "the message is no longer in the inbox"));
            }
            let path = archive_path(&facts);
            if selection_refusal(&[path]).is_some() {
                return Err(refuse(&id, "the message is no longer available for review"));
            }
            paths.push(path);
        } else if archive_eligibility(&facts) != Decision::ArchiveEligible {
            return Err(refuse(&id, "the message is no longer archive-eligible"));
        }
    }
    // #13772 (Architect ruling): the same selection rule as `screen_call`.
    if let Some(reason) = selection_refusal(&paths) {
        return Err(refuse("", reason));
    }
    Ok(())
}
