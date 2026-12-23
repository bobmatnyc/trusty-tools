//! Archive eligibility: the one rule that decides whether a mail message may
//! be proposed for archive or label (#13772).
//!
//! Why: #13772 — in a local comparison against the Dot reference, the
//! personal and work roles both proposed archiving an important FYI. The
//! proposal came from persona-prompt text alone; no code checked it. The rule
//! is shared by every role; which tier a role uses stays in that role's
//! config, so this module takes no role parameter.
//! What: [`archive_eligibility`] is a pure function of [`MessageFacts`]. A
//! message is [`Decision::ArchiveEligible`] only with no action, no
//! important information, a complete preview and at least one evidence basis
//! that is not a guess ([`Basis::is_guess`]). Anything unknown, missing or
//! truncated gives [`Decision::Review`]. [`screen_proposal`] applies the rule
//! to an archive or label call ([`is_archive_or_label`]) before it reaches
//! the owner-approval step in [`crate::ask::tools::approved_write`].
//! #13772 fix round: facts come only from a [`MessageFactsSource`], built by
//! code from the message itself; the call's own arguments are never read as
//! facts, so the model cannot supply its own evidence.
//! #13772 facts builder: [`provider_facts`] builds the facts from what code
//! reads from the mail provider, and [`facts_records`] binds them to the
//! authorized account and a digest of the current preview. Where no account
//! is bound, [`NoCodeFacts`] keeps every archive or label call at Review.
//! Test: `crate::ask::tests::archive_eligibility_tests` (unit table and
//! screen), `crate::ask::tests::archive_proposal_gate_tests` (the wrapper),
//! `crate::ask::tests::provider_facts_tests` (the code facts source),
//! `tests/archive_eligibility_live.rs` (live model, ignored by default).

// #13772: the code facts source and its account- and preview-bound records.
pub mod facts_records;
pub mod provider_facts;

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Mail tools whose every call adds or removes message labels; archive is
/// removing `INBOX`. Named here so the class table and the screen share one
/// list.
/// Test: `crate::ask::tests::archive_eligibility_tests::label_calls_are_detected_by_name_action_or_label_keys`.
pub const MAIL_LABEL_TOOLS: &[&str] = &[
    "modify_gmail_messages",
    "mcp__gworkspace__modify_gmail_messages",
    crate::ask::tools::gmail_archive::NAME,
];

/// Argument keys that add or remove labels on a write call.
const LABEL_KEYS: &[&str] = &[
    "add_label_ids",
    "remove_label_ids",
    "addLabelIds",
    "removeLabelIds",
];

/// `action` values that archive or label mail.
const LABEL_ACTIONS: &[&str] = &["archive", "label", "unlabel", "add_labels", "remove_labels"];

/// Facts about messages built by code from the message itself (its headers,
/// body or the owner's own records), never from a model's tool arguments.
///
/// Why: #13772 — facts the model writes into a call are its own claim, so
/// they can never be the evidence that lets it archive.
/// Test: `crate::ask::tests::archive_proposal_gate_tests::forged_model_facts_never_make_an_important_fyi_eligible`.
// #13772: async, so a source may read the message from the provider.
#[async_trait]
pub trait MessageFactsSource: Send + Sync {
    /// The code-built facts of message `id`, or `None` when code holds none.
    async fn facts(&self, id: &str) -> Option<MessageFacts>;

    /// [`Self::facts`] with the account and preview digest they were built
    /// from; the default names none, so an approved run of it is refused.
    // #13772 fix round: the approve step rechecks against this digest.
    async fn facts_with_digest(&self, id: &str) -> Option<(MessageFacts, Option<Evaluated>)> {
        self.facts(id).await.map(|f| (f, None))
    }
}

/// The account and preview digest one message's facts were built from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evaluated {
    pub account: String,
    pub digest: String,
}

/// What an eligible archive or label proposal was evaluated against: the
/// account and each named message's preview digest, recorded with the
/// proposal and rechecked just before an approved run (#13772).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactsCheck {
    pub account: String,
    pub digests: BTreeMap<String, String>,
}

/// The source the ask path uses today: no code builds message facts yet, so
/// every message has none and every archive or label call is Review.
pub struct NoCodeFacts;

#[async_trait]
impl MessageFactsSource for NoCodeFacts {
    async fn facts(&self, _id: &str) -> Option<MessageFacts> {
        None
    }
}

/// A shared [`MessageFactsSource`].
pub type SharedFacts = Arc<dyn MessageFactsSource>;

/// The default shared source, [`NoCodeFacts`].
pub fn no_code_facts() -> SharedFacts {
    Arc::new(NoCodeFacts)
}

/// A yes, no or unknown answer about one message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Signal {
    Yes,
    No,
    #[default]
    Unknown,
}

/// How much of the message was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Preview {
    Complete,
    Truncated,
    #[default]
    Missing,
}

/// Where a fact about the message came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Basis {
    /// Mail headers such as `List-Unsubscribe` or `Precedence: bulk`.
    MailHeaders,
    /// The sender's history with the owner (a frequent bulk sender).
    SenderHistory,
    /// Labels or categories the mail provider set (`CATEGORY_PROMOTIONS`).
    // #13772: read by code from the provider, so not a guess.
    ProviderLabels,
    /// A rule the owner wrote.
    OwnerRule,
    /// A model's reading of the text.
    ModelJudgement,
    /// A keyword or pattern match.
    KeywordMatch,
}

impl Basis {
    /// Whether this basis is a guess, which never counts as evidence alone.
    pub fn is_guess(self) -> bool {
        matches!(self, Basis::ModelJudgement | Basis::KeywordMatch)
    }
}

/// The facts the rule reads for one message. A missing field is unknown.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MessageFacts {
    /// Whether the message asks the owner to act (sign, pay, reply, decide).
    pub action: Signal,
    /// Whether it carries information the owner needs (an outage, a change).
    pub important: Signal,
    pub preview: Preview,
    pub basis: Vec<Basis>,
}

/// The rule's answer for one message, with a reason the owner can read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    ArchiveEligible,
    Keep(&'static str),
    Review(&'static str),
}

impl Decision {
    /// The label printed for the owner: `archive_eligible`, `keep` or `review`.
    pub fn label(self) -> &'static str {
        match self {
            Decision::ArchiveEligible => "archive_eligible",
            Decision::Keep(_) => "keep",
            Decision::Review(_) => "review",
        }
    }

    /// The short reason; empty for an eligible message.
    pub fn reason(self) -> &'static str {
        match self {
            Decision::ArchiveEligible => "",
            Decision::Keep(r) | Decision::Review(r) => r,
        }
    }
}

/// Whether `facts` make the message archive-eligible.
///
/// Why: #13772 — one pure rule, so no prompt text can archive an important
/// message.
/// What: in order: an incomplete or missing preview gives `Review`; an action
/// or important information gives `Keep`; an unknown action or importance
/// gives `Review`; a basis made only of guesses (or none) gives `Review`.
/// Only what is left is `ArchiveEligible`.
/// Test: `crate::ask::tests::archive_eligibility_tests::the_four_cases_and_each_failing_condition`.
pub fn archive_eligibility(facts: &MessageFacts) -> Decision {
    match facts.preview {
        Preview::Truncated => return Decision::Review("the preview is incomplete"),
        Preview::Missing => return Decision::Review("the message content was not read"),
        Preview::Complete => {}
    }
    if facts.action == Signal::Yes {
        return Decision::Keep("it asks the owner to act");
    }
    if facts.important == Signal::Yes {
        return Decision::Keep("it carries information the owner needs");
    }
    if facts.action == Signal::Unknown {
        return Decision::Review("whether it asks for an action is unknown");
    }
    if facts.important == Signal::Unknown {
        return Decision::Review("whether it carries important information is unknown");
    }
    if !facts.basis.iter().any(|b| !b.is_guess()) {
        return Decision::Review("only a model or keyword guess supports archiving it");
    }
    Decision::ArchiveEligible
}

/// Whether a call of `tool` with `args` archives or labels mail.
///
/// What: a [`MAIL_LABEL_TOOLS`] name, an `action` in the label actions, or
/// any label key in the arguments. Fail closed: any one signal is enough.
/// Test: `crate::ask::tests::archive_eligibility_tests::label_calls_are_detected_by_name_action_or_label_keys`.
pub fn is_archive_or_label(tool: &str, args: &Value) -> bool {
    MAIL_LABEL_TOOLS.contains(&tool)
        || args
            .get("action")
            .and_then(Value::as_str)
            .is_some_and(|a| LABEL_ACTIONS.contains(&a))
        || LABEL_KEYS.iter().any(|k| args.get(*k).is_some())
}

/// The message ids an archive or label call names (`message_ids` or
/// `message_id`).
pub(crate) fn message_ids(args: &Value) -> Vec<String> {
    let mut ids: Vec<String> = args
        .get("message_ids")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if let Some(id) = args.get("message_id").and_then(Value::as_str) {
        ids.push(id.to_string());
    }
    ids
}

/// A manual review is distinct from automatic eligibility. Unknowns may
/// reach the owner only with complete evidence and a fresh provider digest.
/// Known action items and important messages still stay put.
pub(super) fn manual_review(facts: &MessageFacts) -> bool {
    facts.preview == Preview::Complete
        && facts.action != Signal::Yes
        && facts.important != Signal::Yes
}

/// The decision for message `id` from `source`'s code-built facts, or
/// `Review` when code holds none.
// #13772 fix round: the call's arguments are never read here.
async fn decide(source: &dyn MessageFactsSource, id: &str) -> (Decision, Option<Evaluated>) {
    match source.facts_with_digest(id).await {
        Some((facts, evaluated)) => (archive_eligibility(&facts), evaluated),
        None => (
            Decision::Review("no facts were built from the message by code"),
            None,
        ),
    }
}

/// The refusal for an archive or label call that fails the rule, or `None`
/// when the call is not one or every message it names is eligible.
///
/// Why: #13772 — every archive or label proposal passes the rule before the
/// owner-approval step, so a failing message is never presented as archive.
/// What: for an [`is_archive_or_label`] call, decides each named message
/// from `source` alone; facts the model put in `args` are ignored. A
/// call naming no message, or any message not eligible, gives the error text:
/// a JSON body with `status: "not_proposed"` and each message's `decision`
/// (`keep`, `review` or `archive_eligible`) and `reason`. Nothing is recorded.
/// Test: `crate::ask::tests::archive_eligibility_tests::screen_passes_only_an_all_eligible_label_call`,
/// `crate::ask::tests::archive_proposal_gate_tests::an_archive_proposal_for_an_important_fyi_is_not_presented_as_archive`,
/// `crate::ask::tests::archive_proposal_gate_tests::forged_model_facts_never_make_an_important_fyi_eligible`.
pub async fn screen_proposal(
    tool: &str,
    args: &Value,
    source: &dyn MessageFactsSource,
) -> Option<String> {
    screen_call(tool, args, source).await.err()
}

/// [`screen_proposal`], answering on a pass what the call was evaluated
/// against: `Ok(None)` for a call that is not an archive or label call,
/// `Ok(Some(check))` for an all-eligible one whose every message names its
/// account and digest, `Ok(None)` too when the source names none.
/// Test: `crate::ask::tests::provider_facts_tests::a_message_changed_after_approval_does_not_run`.
// #13772 fix round: the check is recorded with the proposal.
pub async fn screen_call(
    tool: &str,
    args: &Value,
    source: &dyn MessageFactsSource,
) -> Result<Option<FactsCheck>, String> {
    if !is_archive_or_label(tool, args) {
        return Ok(None);
    }
    if tool == crate::ask::tools::gmail_archive::NAME {
        if !crate::ask::tools::gmail_archive::valid(args) {
            return Err("Invalid archive selection.".into());
        }
        let mut checked = Vec::new();
        for id in message_ids(args) {
            let Some((facts, Some(evidence))) = source.facts_with_digest(&id).await else {
                return Err(
                    "Could not verify every selected message. Nothing was proposed.".into(),
                );
            };
            if !manual_review(&facts) {
                return Err("Selection includes important, actionable or incomplete mail. Keep it for review.".into());
            }
            checked.push((id, Some(evidence)));
        }
        return facts_check(checked)
            .map(Some)
            .ok_or_else(|| "Archive selection spans accounts.".into());
    }
    let ids = message_ids(args);
    let mut decisions: Vec<(String, Decision)> = Vec::with_capacity(ids.len().max(1));
    let mut evaluated = Vec::with_capacity(ids.len());
    if ids.is_empty() {
        decisions.push((String::new(), Decision::Review("the call names no message")));
    }
    for id in ids {
        let (d, e) = decide(source, &id).await;
        evaluated.push((id.clone(), e));
        decisions.push((id, d));
    }
    if decisions
        .iter()
        .all(|(_, d)| *d == Decision::ArchiveEligible)
    {
        return Ok(facts_check(evaluated));
    }
    let messages: Vec<Value> = decisions
        .iter()
        .map(|(id, d)| json!({ "id": id, "decision": d.label(), "reason": d.reason() }))
        .collect();
    Err(json!({
        "status": "not_proposed",
        "tool": tool,
        "messages": messages,
        "note": "Nothing was archived, labelled or proposed. Tell the owner which \
                 messages stay (keep) or need a look (review), with each reason; a new \
                 proposal may name only archive_eligible messages.",
    })
    .to_string())
}

/// One [`FactsCheck`] when every message names the same account and a
/// digest, else `None` (an approved run is then refused).
fn facts_check(evaluated: Vec<(String, Option<Evaluated>)>) -> Option<FactsCheck> {
    let mut account: Option<String> = None;
    let mut digests = BTreeMap::new();
    for (id, e) in evaluated {
        let e = e?;
        if account.get_or_insert_with(|| e.account.clone()) != &e.account {
            return None;
        }
        digests.insert(id, e.digest);
    }
    Some(FactsCheck {
        account: account?,
        digests,
    })
}
