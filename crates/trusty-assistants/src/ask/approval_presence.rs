//! The presence step of an owner chat grant (#12975 PR 2b).
//!
//! Why: #13321: the owner's chat yes
//! ([`AskOrigin::ChatOwner`]) grants a mail, an invite copy, a calendar
//! event, a file save, a Workspace edit and a memory change with no Touch ID.
//! A kind outside [`CHAT_YES_KINDS`] still needs an answer at this Mac's
//! Touch ID or password prompt. `ta approve` keeps Touch ID, and handoffs and
//! `pa-` actions are unchanged: neither goes through this step.
//! What: [`seal`] runs `PresenceGate::seal` for one pending action, without
//! the store lock, with the action and its stored facts as the prompt
//! ([`super::prompt`]), and binds the proof to the action: audience [`ACTION_AUDIENCE`], key the `wa-` id,
//! assistant the instance, sender `architect::sender`, kind the action kind
//! and a body hash over [`ActionFacts::text`]. [`confirm`] runs under the
//! store lock again: `proof::verify` must pass against the stored proposal
//! at the clock now (120 s lifetime), the proof must name this id and
//! instance, and the turn must still run. Every failure is
//! [`Refused::Presence`] and consumes nothing. #13600, #13321: [`needed`] is
//! false for the kinds an owner chat yes grants without this step
//! ([`CHAT_YES_KINDS`]), so today the step runs only for a kind not listed.
//! Production uses `LivePresence`: the LocalAuthentication prompt, the
//! process's account, the Keychain key read without a dialog, urandom
//! nonces and the system clock. Tests install a fake per instance home
//! (`test_seam::install`); no environment variable, config key or flag
//! reaches this choice.
//! Test: `crate::ask::tests::chat_owner_presence_tests` — the whole module.
//!
//! [`AskOrigin::ChatOwner`]: crate::ask::AskOrigin::ChatOwner

use std::path::Path;
use std::sync::Arc;

use super::prompt::stored_line;
use super::{ApprovalCtx, Entry, Refused};
use crate::ask::invite::KIND_INVITE_PRIVATE_COPY;
use crate::ask::mail::SEND_MAIL_KIND;
use crate::ask::memory_change::CHANGE_KIND;
use crate::ask::owner_event::KIND_OWNER_EVENT_RESCHEDULE;
use crate::ask::save_markdown::gated::{KIND_PROJECT_SAVE, KIND_RESTORE};
use crate::ask::tools::approved_write::ACTION_AUDIENCE;
use crate::ask::workspace_edit::{KIND_DOC_APPEND, KIND_DOC_REPLACE, KIND_SHEET_WRITE};
use crate::assistants::AssistantInstanceId;
use crate::handoff::approval_gate::GateError;
use crate::handoff::architect;
use crate::handoff::proof::{self, ApprovalProof, Binding, ProofKey};

/// The first line of the block an owner chat proof covers.
const ACTION_DOMAIN: &str = "trusty-assistants.write-approval\n";

/// The presence check, key and clock one owner chat grant uses (#12975).
///
/// Why: the prompt, the Keychain and the clock are seams, so the gate's
/// tests run with no prompt, no Keychain and a set clock.
/// What: `seal` asks for presence and seals the proof of `binding`; `key`
/// is the key proofs are sealed with; `now` is Unix seconds at the check
/// under the store lock.
/// Test: `crate::ask::tests::chat_owner_presence_tests::a_consumed_id_cannot_be_granted_again`.
pub(crate) trait ActionPresence: Send + Sync {
    /// Ask the owner at this Mac to approve `request` as action `id` of
    /// `assistant`, then seal the proof of `binding`.
    fn seal(
        &self,
        assistant: &str,
        id: &str,
        request: &str,
        binding: Binding<'_>,
    ) -> Result<ApprovalProof, GateError>;

    /// The key proofs are sealed with.
    fn key(&self) -> Result<ProofKey, GateError>;

    /// Unix seconds now.
    fn now(&self) -> i64;
}

/// What a proof for one pending action binds (#12975).
///
/// Why: a proof sealed for one action must fail for any other id, payload,
/// thread, account or proposal position.
/// What: the stored proposal's fields; [`ActionFacts::text`] is the block
/// the proof's body hash covers.
/// Test: `crate::ask::tests::chat_owner_presence_tests::the_proof_binds_one_action_and_fails_for_any_other`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ActionFacts<'a> {
    pub id: &'a str,
    pub instance: &'a str,
    pub thread_id: &'a str,
    pub account: &'a str,
    pub kind: &'a str,
    pub payload_sha256: &'a str,
    pub owner_turns: usize,
    pub anchor_sha256: Option<&'a str>,
}

impl<'a> ActionFacts<'a> {
    /// The facts of stored proposal `entry`, whose id is `id`.
    fn of(id: &'a str, entry: &'a Entry) -> Self {
        Self {
            id,
            instance: &entry.instance,
            thread_id: &entry.thread_id,
            account: &entry.account,
            kind: &entry.kind,
            payload_sha256: &entry.payload_sha256,
            owner_turns: entry.owner_turns,
            anchor_sha256: entry.anchor_sha256.as_deref(),
        }
    }

    /// The canonical block: [`ACTION_DOMAIN`], then one line per field,
    /// written `<name>=<byte length>:<value>`, so no value can pose as
    /// another field. An absent anchor is the empty value.
    pub(crate) fn text(&self) -> String {
        let count = self.owner_turns.to_string();
        let fields = [
            ("id", self.id),
            ("instance", self.instance),
            ("thread", self.thread_id),
            ("account", self.account),
            ("kind", self.kind),
            ("payload_sha256", self.payload_sha256),
            ("owner_turns", count.as_str()),
            ("anchor_sha256", self.anchor_sha256.unwrap_or("")),
        ];
        let mut text = String::from(ACTION_DOMAIN);
        for (name, value) in fields {
            text.push_str(&format!("{name}={}:{value}\n", value.len()));
        }
        text
    }
}

/// The binding of an owner chat proof: [`ACTION_AUDIENCE`], `sender`,
/// `kind`, never urgent, over `text`.
/// Test: `crate::ask::tests::chat_owner_presence_tests::the_proof_binds_one_action_and_fails_for_any_other`.
pub(crate) fn binding<'a>(sender: &'a str, kind: &'a str, text: &'a str) -> Binding<'a> {
    Binding {
        aud: ACTION_AUDIENCE,
        sender,
        kind,
        urgent: false,
        text,
    }
}

/// The stored kinds an owner chat yes grants with no presence step.
///
/// Why: #13321: after the app is
/// unlocked, the owner's chat yes is enough for a mail, an invite copy, a
/// calendar event, a file save and a Workspace edit; #13600 a memory change.
/// What: exact kind names. Handoffs and `pa-` actions use other stores and
/// keep `ta approve` (PR 2).
/// Test: `crate::ask::tests::chat_yes_tests::only_the_listed_kinds_skip_presence`.
pub(crate) const CHAT_YES_KINDS: &[&str] = &[
    SEND_MAIL_KIND,
    KIND_INVITE_PRIVATE_COPY,
    KIND_OWNER_EVENT_RESCHEDULE,
    KIND_PROJECT_SAVE,
    KIND_RESTORE,
    KIND_DOC_APPEND,
    KIND_DOC_REPLACE,
    KIND_SHEET_WRITE,
    CHANGE_KIND,
];

/// Whether an owner chat grant of an action of `kind`, the kind of the stored
/// proposal, needs presence: every kind not in [`CHAT_YES_KINDS`] (#13600,
/// #13321), so a new kind needs it.
/// Test: `crate::ask::tests::chat_yes_tests::only_the_listed_kinds_skip_presence`,
/// `crate::ask::tests::chat_owner_presence_tests::an_unlisted_kind_needs_presence`.
pub(super) fn needed(kind: &str) -> bool {
    !CHAT_YES_KINDS.contains(&kind)
}

/// The proof sender of `ctx`'s instance, as `ta approve` names it.
fn sender(ctx: &ApprovalCtx) -> Result<String, String> {
    match AssistantInstanceId::new(&ctx.instance) {
        Ok(id) => Ok(architect::sender(&id)),
        Err(e) => Err(e.to_string()),
    }
}

/// Ask for presence at this Mac for proposal `id`, then seal its proof.
///
/// Why: #12975 — an owner chat yes to a kind that is [`needed`] grants only
/// with the owner at the Mac.
/// What: runs without the store lock. Shows the action and its facts
/// ([`stored_line`]) from the stored payload, and refuses before the prompt
/// when they cannot be read or do not match the stored hash; then seals the
/// binding of `entry`'s [`ActionFacts::text`]. Every
/// gate failure (SSH, no account, declined or timed out, unavailable, a
/// missing key, a nonce or seal failure) is [`Refused::Presence`].
/// Test: `crate::ask::tests::chat_owner_presence_tests::the_prompt_text_comes_from_the_stored_action`,
/// `crate::ask::tests::chat_owner_presence_tests::every_failed_presence_outcome_refuses_and_consumes_nothing`.
pub(super) fn seal(ctx: &ApprovalCtx, id: &str, entry: &Entry) -> Result<ApprovalProof, Refused> {
    let refused = |reason: String| Refused::Presence {
        id: id.to_string(),
        reason,
    };
    let who = sender(ctx).map_err(refused)?;
    let shown = stored_line(&entry.kind, entry.payload.as_ref(), &entry.payload_sha256);
    let shown = shown.map_err(refused)?;
    let text = ActionFacts::of(id, entry).text();
    let bound = binding(&who, &entry.kind, &text);
    presence_for(&ctx.home)
        .seal(&ctx.instance, id, &shown, bound)
        .map_err(|e| refused(e.to_string()))
}

/// Check `proof` under the store lock again, just before the grant is
/// consumed (#12975).
///
/// Why: the prompt ran without the lock, so the proof may have aged past
/// its lifetime and the turn may have ended.
/// What: `proof::verify` against the binding rebuilt from the stored
/// proposal `entry`, at the presence clock now; the proof must name `id`
/// and the instance; a turn that no longer runs ([`super::AskTurn::is_live`])
/// refuses. Any failure is [`Refused::Presence`].
/// Test: `crate::ask::tests::chat_owner_presence_tests::an_expired_proof_is_refused_at_the_append`,
/// `crate::ask::tests::chat_owner_presence_tests::a_presence_granted_after_cancel_runs_nothing`.
pub(super) fn confirm(
    ctx: &ApprovalCtx,
    id: &str,
    entry: &Entry,
    proof: &ApprovalProof,
) -> Result<(), Refused> {
    let refused = |reason: String| Refused::Presence {
        id: id.to_string(),
        reason,
    };
    let presence = presence_for(&ctx.home);
    let who = sender(ctx).map_err(refused)?;
    let text = ActionFacts::of(id, entry).text();
    let bound = binding(&who, &entry.kind, &text);
    let key = presence.key().map_err(|e| refused(e.to_string()))?;
    let now = presence.now();
    let verified = proof::verify(&key, proof, bound, now);
    verified.map_err(|e| refused(e.to_string()))?;
    if proof.key != id || proof.assistant != ctx.instance {
        return Err(refused("the proof names another action".into()));
    }
    // #12975 criterion 11: a prompt answered after its turn ended runs nothing.
    if !ctx.turn.is_live() {
        return Err(refused("the chat turn ended during the prompt".into()));
    }
    Ok(())
}

/// The presence an owner chat grant in instance home `home` uses: the
/// fake a test installed for that home, else none (#12975).
#[cfg(test)]
fn presence_for(home: &Path) -> Arc<dyn ActionPresence> {
    test_seam::installed(home)
}

/// The presence an owner chat grant uses: the prompt at this Mac.
#[cfg(not(test))]
fn presence_for(_home: &Path) -> Arc<dyn ActionPresence> {
    Arc::new(live::LivePresence)
}

/// The production presence. Not compiled under `cfg(test)`, so no test can
/// reach the real prompt or Keychain.
#[cfg(not(test))]
mod live {
    use trusty_common::presence_local::LocalAuthenticator;

    use super::ActionPresence;
    use crate::handoff::approval_gate::{
        GateError, KeySource, KeychainKeys, PresenceGate, process_owner,
    };
    use crate::handoff::proof::{ApprovalProof, Binding, ProofKey, UrandomNonces};

    /// Why a missing key refuses: the daemon never makes one.
    const NO_KEY: &str = "no approval key exists; run `ta approve` once at this Mac to make it";

    /// The approval key read from the Keychain without a dialog (#12975).
    ///
    /// Why: a turn must not wait on a Keychain dialog in the daemon.
    /// What: [`KeychainKeys::read_without_prompt`]; no item is
    /// [`GateError::Key`], and nothing is created.
    struct PromptlessKeys;

    impl KeySource for PromptlessKeys {
        fn load_or_create(&self) -> Result<ProofKey, GateError> {
            let stored = KeychainKeys.read_without_prompt()?;
            stored.ok_or_else(|| GateError::Key(NO_KEY.into()))
        }
    }

    /// The LocalAuthentication prompt, the process's account, the
    /// promptless key, urandom nonces and the system clock.
    pub(super) struct LivePresence;

    impl ActionPresence for LivePresence {
        fn seal(
            &self,
            assistant: &str,
            id: &str,
            request: &str,
            binding: Binding<'_>,
        ) -> Result<ApprovalProof, GateError> {
            let env = |name: &str| std::env::var_os(name);
            let clock = || chrono::Utc::now().timestamp();
            // #12975: the dialog shows the text; the daemon has no terminal.
            let show = |_: &str| {};
            let gate = PresenceGate {
                presence: &LocalAuthenticator,
                owner: &process_owner,
                keys: &PromptlessKeys,
                nonces: &UrandomNonces,
                env: &env,
                clock: &clock,
                show: &show,
            };
            gate.seal(assistant, id, request, binding)
        }

        fn key(&self) -> Result<ProofKey, GateError> {
            PromptlessKeys.load_or_create()
        }

        fn now(&self) -> i64 {
            chrono::Utc::now().timestamp()
        }
    }
}

/// The per-home fake presence tests install (#12975).
///
/// Why: a task-local is not visible inside `spawn_blocking`, where the
/// write tools call the gate, so a fake is keyed by the instance home.
/// What: [`install`] registers a fake for one home until its guard drops; a
/// home with none is never available, so no test can reach a prompt.
/// Compiled only under `cfg(test)`.
#[cfg(test)]
pub(crate) mod test_seam {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use super::ActionPresence;
    use crate::handoff::approval_gate::GateError;
    use crate::handoff::proof::{ApprovalProof, Binding, ProofKey};

    /// Why a home without a fake has no presence.
    const NONE: &str = "no test presence is installed for this home";

    /// Every installed fake, by instance home.
    type Fakes = Vec<(PathBuf, Arc<dyn ActionPresence>)>;

    static INSTALLED: Mutex<Fakes> = Mutex::new(Vec::new());

    /// Keeps a fake installed for one home; dropping it removes the fake.
    pub(crate) struct Installed(PathBuf);

    impl Drop for Installed {
        fn drop(&mut self) {
            let mut fakes = INSTALLED.lock().unwrap_or_else(|e| e.into_inner());
            fakes.retain(|(home, _)| home != &self.0);
        }
    }

    /// Use `presence` for every owner chat grant in `home` until the
    /// returned guard drops.
    pub(crate) fn install(home: &Path, presence: Arc<dyn ActionPresence>) -> Installed {
        let mut fakes = INSTALLED.lock().unwrap_or_else(|e| e.into_inner());
        fakes.retain(|(installed, _)| installed != home);
        fakes.push((home.to_path_buf(), presence));
        Installed(home.to_path_buf())
    }

    /// The fake installed for `home`, else one that is never available.
    pub(super) fn installed(home: &Path) -> Arc<dyn ActionPresence> {
        let fakes = INSTALLED.lock().unwrap_or_else(|e| e.into_inner());
        match fakes.iter().find(|(installed, _)| installed == home) {
            Some((_, presence)) => Arc::clone(presence),
            None => Arc::new(Absent),
        }
    }

    /// The presence of a home with no fake: never available.
    struct Absent;

    impl ActionPresence for Absent {
        fn seal(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: Binding<'_>,
        ) -> Result<ApprovalProof, GateError> {
            Err(GateError::Unavailable(NONE.into()))
        }

        fn key(&self) -> Result<ProofKey, GateError> {
            Err(GateError::Key(NONE.into()))
        }

        fn now(&self) -> i64 {
            0
        }
    }
}
