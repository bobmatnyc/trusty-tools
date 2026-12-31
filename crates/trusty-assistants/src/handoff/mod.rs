//! `ta handoff`: hand one task from an assistant instance to tm or tc
//! (#11650, slice 3c).
//!
//! Why: slice 3 of the Trusty Assistants plan. An instance can pass work to
//! trusty-mpm (`tm`) or trusty-code (`tc`). No result polling, no callbacks.
//! The command returns the handle. #12453: the ask path never calls
//! [`handoff`] itself; it writes a proposal that `ta approve` dispatches
//! (`approvals`).
//! What:
//! - [`parse_args`] — `<instance> --to tm|tc [--key <key>] [--] <task…>`;
//!   the target is always explicit, the task text is passed through.
//! - [`handoff`] — the flow over a [`Ledger`] and the two clients:
//!   key check, intent, dispatch, completion, all under the ledger lock.
//! - tm: the first handoff of an instance creates one durable session and
//!   the ledger records its id; later handoffs send into it. A session tm
//!   reports gone is REPLACED by a new one, recorded as
//!   [`TmSessionUse::Replaced`] and printed. A stopped or errored session is
//!   REPORTED as a failure, because it is resumable and replacing it would
//!   orphan it.
//! - tc: `task.run`; the returned `session_id` is the handle. #13648: a new
//!   tc key mints a managed session id (a UUID), stores it in its intent row
//!   before the dispatch and sends it as `managed_session_id`; tcode echoes
//!   it as the handle and keeps the session, result included, across a
//!   restart. A replay of a key that is not dispatched reads tcode by that
//!   id first (`session.status`, then `session.create` in the handoff's
//!   project) and runs only when tcode holds no run under it.
//! - `ledger` — the jsonl ledger; `clients` — the client boundary.
//! - `approvals` — pending proposals and `ta approve` (#12453).
//! - `architect` — the Architect target, reached only through `ta approve`
//!   (#12453 M22).
//! - `approval_gate`, `proof` — the presence check and the sealed proof
//!   `ta approve --yes` needs before it dispatches (#13004).
//! - `status` — `--status` / `--result`: the ledgers and the target's live
//!   state, read without dispatching or writing (#12797).
//! - `cancel` — `--cancel <key>`: stop a dispatched key's work at its target
//!   once, recorded before and after the call (#12797).
//! - `notify` — the one thread turn the `ta plan run` tick posts when a keyed
//!   tc handoff finishes, recorded before and after the post (#12797).
//!
//! Test: `tests` — `ledger_tests`, `flow_tests`, `client_tests`, `args_tests`,
//! `cancel_tests`, `notify_tests`.

// #13004: the presence check and Keychain key in front of `ta approve --yes`.
pub mod approval_gate;
// #12453: the approval gate between the ask tool and a dispatch.
pub mod approvals;
// #12453 M22: the Architect as a proposal-only handoff target.
pub mod architect;
// #14492: the Architect's answers, posted once into their chat.
pub mod architect_answers;
// #14492: the messages an assistant sent the Architect, and their state.
pub mod architect_requests;
// #14492: the Architect's replies and task states, read only.
pub mod architect_folder;
// #12797: `ta handoff <instance> --cancel <key>`.
pub mod cancel;
pub mod clients;
// #13350: the owner's decline of a pending proposal.
pub mod decline;
// See #12453: a tm or tc handoff binds only an isolated project_dir.
pub mod isolation;
pub mod ledger;
// #12797: the finished-handoff turn the plan runner posts.
pub mod notify;
// #12453: `ta handoff <instance> --resolve <key>`.
pub mod resolve;
// #12797: `ta handoff <instance> --status|--result`, read-only.
pub mod status;
// #13006: the nonces `ta handoff verify` has accepted.
pub mod nonce_store;
// #13004: the sealed approval proof, platform-neutral.
pub mod proof;
// #13006: `ta handoff verify`, the Architect's proof check.
pub mod verify_cmd;

#[cfg(test)]
pub(crate) mod tests;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use approvals::{report_json, shown_result};
pub use architect::{ArchitectClient, StdioArchitect};
pub use clients::{CallError, StdioTm, TcClient, TmClient, TmSessionState, UdsTc};
pub use decline::decline_reply;
pub use ledger::{
    DelegationStatus, LEDGER_FILE, Ledger, LedgerEntry, LedgerRecord, LedgerSnapshot,
    OpenDelegation, Outcome, TmSessionUse,
};
pub use resolve::{ResolveReport, resolve};

use crate::assistants::AssistantHome;
use crate::assistants::project::read_home_config;

/// Longest accepted idempotency key, in characters.
pub const MAX_KEY_CHARS: usize = 128;

/// Where a handoff goes. There is no default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// trusty-mpm, through its durable managed session.
    Tm,
    /// trusty-code, through `task.run`.
    Tc,
    /// The Architect, through `architect_send`; only `ta approve` sends to it.
    // #12453 M22
    Architect,
}

impl Target {
    /// Parse `tm`, `tc` or `architect`; anything else is
    /// [`HandoffError::UnknownTarget`].
    /// Test: `tests::args_tests::the_target_is_required_and_checked`.
    pub fn parse(raw: &str) -> Result<Self, HandoffError> {
        match raw {
            "tm" => Ok(Self::Tm),
            "tc" => Ok(Self::Tc),
            "architect" => Ok(Self::Architect),
            other => Err(HandoffError::UnknownTarget(other.to_string())),
        }
    }

    /// `tm`, `tc` or `architect`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tm => "tm",
            Self::Tc => "tc",
            Self::Architect => "architect",
        }
    }
}

/// A parsed `ta handoff` command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffArgs {
    /// The instance id, as typed.
    pub instance: String,
    /// The explicit target.
    pub target: Target,
    /// The idempotency key; `None` mints a fresh one.
    pub key: Option<String>,
    /// The task text, never interpreted.
    pub task: String,
}

/// Parse the words after `handoff`.
///
/// What: the first word is the instance. Then `--to <t>`, `--to=<t>`,
/// `--key <k>` and `--key=<k>` in any order, until `--` or the first other
/// word. The remaining words, joined with single spaces, are the task, byte
/// for byte; flags after that point are task text. `--to` is required.
/// `--status`, `--result`, `--session`, `--resolve` or `--cancel` (or its
/// `=` form) anywhere after the instance and before the `--` that ends the
/// options is [`HandoffError::MisplacedQuery`]: a request about a handoff
/// never starts one. #13604: after that `--` it is task text, as `--help`
/// documents.
/// Test: `tests::args_tests::the_target_is_required_and_checked`,
/// `tests::args_tests::task_words_after_the_flags_are_kept_verbatim`,
/// `tests::args_tests::a_query_word_after_the_terminator_is_task_text`,
/// `tests::args_tests::a_misplaced_cancel_is_refused_like_the_other_query_words`,
/// `tests::status_tests::a_reordered_status_request_dispatches_nothing`.
pub fn parse_args(rest: &[String]) -> Result<HandoffArgs, HandoffError> {
    let Some((instance, mut words)) = rest.split_first() else {
        return Err(HandoffError::Usage);
    };
    // #13604: the words before the `--` that ends the options; a `--` read as
    // the value of `--key` ends nothing.
    let options = &words[..options_end(words)];
    // #12797: `--to tc --status k1` once started a task whose text was `--status k1`.
    if let Some(word) = options.iter().find(|w| is_query_flag(w.as_str())) {
        return Err(HandoffError::MisplacedQuery(word.clone()));
    }
    let (mut target, mut key) = (None, None);
    loop {
        let (flag, value, used) = match words {
            [w, ..] if w == "--" => {
                words = &words[1..];
                break;
            }
            [w, ..] if w.starts_with("--to=") => ("--to", Some(&w[5..]), 1),
            [w, ..] if w.starts_with("--key=") => ("--key", Some(&w[6..]), 1),
            [w, v, ..] if w == "--to" || w == "--key" => (flag_name(w), Some(v.as_str()), 2),
            [w] if w == "--to" || w == "--key" => (flag_name(w), None, 1),
            _ => break,
        };
        let Some(value) = value else {
            return Err(HandoffError::MissingValue(flag));
        };
        if flag == "--to" {
            target = Some(Target::parse(value)?);
        } else {
            key = Some(value.to_string());
        }
        words = &words[used..];
    }
    let target = target.ok_or(HandoffError::NoTarget)?;
    // #12453 M22: an Architect message carries the assistant's envelope,
    // which only a proposal records.
    if target == Target::Architect {
        return Err(HandoffError::ArchitectNeedsProposal);
    }
    Ok(HandoffArgs {
        instance: instance.clone(),
        target,
        key,
        task: words.join(" "),
    })
}

/// The index of the `--` that ends the options in `words`, else `words.len()`.
///
/// What: walks `words` as [`parse_args`] reads its flags: `--to` and `--key`
/// take the next word as their value, `--to=` and `--key=` forms take none;
/// the first other word ends the walk with no `--` found (#13604).
/// Test: `tests::args_tests::a_query_word_after_the_terminator_is_task_text`.
fn options_end(words: &[String]) -> usize {
    let mut at = 0;
    while let Some(word) = words.get(at) {
        match word.as_str() {
            "--" => return at,
            "--to" | "--key" => at += 2,
            w if w.starts_with("--to=") || w.starts_with("--key=") => at += 1,
            _ => break,
        }
    }
    words.len()
}

/// Whether `word` is `--status`, `--result`, `--session`, `--resolve` or
/// (#13604) `--cancel`, bare or as `--flag=value` (#12797).
/// Test: `tests::args_tests::a_misplaced_cancel_is_refused_like_the_other_query_words`.
fn is_query_flag(word: &str) -> bool {
    ["--status", "--result", "--session", "--resolve", "--cancel"]
        .iter()
        .any(|flag| {
            word.strip_prefix(*flag)
                .is_some_and(|tail| tail.is_empty() || tail.starts_with('='))
        })
}

/// The text of [`HandoffError::MisplacedQuery`] for `word`, as typed.
///
/// Why: #13604 — `--session` was told to directly follow the instance, which
/// is the one place it is refused too; it goes after `--status`/`--result`.
/// Test: `tests::args_tests::a_misplaced_query_word_names_its_form_and_the_workaround`.
fn misplaced_query(word: &str) -> String {
    let form = if word.starts_with("--session") {
        "goes after --status or --result: ta handoff <instance> \
         --status|--result --session <id> --to tm|tc"
    } else {
        "must directly follow the instance: ta handoff <instance> \
         --status|--result <key>, --resolve <key> or --cancel <key>"
    };
    format!("`{word}` {form}; to send it as task text, put it after `--`; nothing was dispatched")
}

/// The `'static` spelling of a flag word already known to be one.
fn flag_name(word: &str) -> &'static str {
    if word == "--to" { "--to" } else { "--key" }
}

/// What a successful handoff reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HandoffReport {
    /// The idempotency key; pass it again with `--key` to retry safely.
    pub key: String,
    pub target: Target,
    /// The target's handle: the tm managed session id or the tc session id.
    pub handle: String,
    /// tm only: created, reused or replaced.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tm_session: Option<TmSessionUse>,
    /// True when the key was already dispatched and nothing was sent now.
    pub replayed: bool,
}

/// A handoff that did not produce a handle.
///
/// Why: the Fail-Open Check. Every way a handoff can stop short is a variant;
/// none carries a handle as if it had succeeded.
#[derive(Debug, Error)]
pub enum HandoffError {
    /// The command line had no instance.
    #[error(
        "usage: ta handoff <instance> --to tm|tc [--key <key>] [--] <task…>\n   \
         or: ta handoff <instance> --resolve <key> [--note <text>]\n   \
         or: ta handoff <instance> --status|--result <key>\n   \
         or: ta handoff <instance> --status|--result --session <id> --to tm|tc\n   \
         or: ta handoff <instance> --cancel <key>"
    )]
    Usage,
    /// #12453: the instance is stopped; nothing was read, written or sent.
    #[error("{0}")]
    Stopped(String),
    /// #12453: `--resolve` named a key the ledger has never seen.
    #[error("no handoff with key `{key}` is in the ledger")]
    UnknownKey { key: String },
    /// `--to` was not given. There is no default target.
    #[error("ta handoff needs `--to tm` or `--to tc`; there is no default target")]
    NoTarget,
    /// `--to` named something other than `tm` or `tc`.
    #[error("unknown handoff target `{0}`; expected `tm`, `tc` or `architect`")]
    UnknownTarget(String),
    /// `ta handoff --to architect`: the Architect takes only approved proposals.
    #[error(
        "the Architect takes only an assistant's proposal: use propose_handoff, then `ta approve`"
    )]
    ArchitectNeedsProposal,
    /// #12797: a status, result, session, resolve or cancel flag came after
    /// other words; nothing was dispatched. #13604: the text names the form the
    /// flag belongs to and the `--` route for task text.
    #[error("{}", misplaced_query(.0))]
    MisplacedQuery(String),
    /// A flag was the last word.
    #[error("`{0}` needs a value")]
    MissingValue(&'static str),
    /// The task text was empty or whitespace only.
    #[error("the task is empty")]
    EmptyTask,
    /// The key is empty, too long or holds a control character.
    #[error("invalid idempotency key: {0}")]
    InvalidKey(String),
    /// #12797: a cancel is recorded for the key; it never dispatches or
    /// replays again.
    #[error("handoff `{key}` was cancelled; it is not dispatched or replayed")]
    Cancelled { key: String },
    /// #12797: the target's state could not be read, so the cancel sent
    /// nothing and wrote nothing.
    #[error(
        "cannot read the state of handoff `{key}` at its target: {detail}; nothing was sent or written"
    )]
    CancelUnverified { key: String, detail: String },
    /// #12797: the target's cancel call failed. The cancel request stays in
    /// the ledger and no `cancelled` row is written; `--cancel` again reads
    /// the target before it calls.
    #[error(
        "cancel of handoff `{key}` at {} failed: {detail}; the request stays recorded, and `--cancel` again reads the target before it retries",
        target.as_str()
    )]
    CancelFailed {
        key: String,
        target: Target,
        detail: String,
    },
    /// The key was used before for a different target or task.
    #[error("idempotency key `{key}` was already used for a different target or task")]
    KeyConflict { key: String },
    /// The instance's `config.toml` could not be read.
    #[error("cannot read the instance's config: {0}")]
    Config(#[source] crate::assistants::AssistantError),
    /// A ledger line is not a valid record.
    // #12453: "ledger", not "handoff ledger" — the approvals file shares it.
    #[error("ledger `{}` line {line} is corrupt: {reason}", path.display())]
    CorruptLedger {
        path: PathBuf,
        line: usize,
        reason: String,
    },
    /// The ledger could not be opened, locked, read or written.
    #[error("ledger `{}` could not be used: {source}", path.display())]
    LedgerIo {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// Nothing was dispatched; a retry with the same key may dispatch.
    /// #13648: for a key with a stored managed session id, the retry reads
    /// tcode by that id first and runs only when tcode holds no run.
    #[error("handoff `{key}` to {} failed: {detail}", target.as_str())]
    Failed {
        key: String,
        target: Target,
        detail: String,
    },
    /// The work may or may not have been dispatched. Never success. A key
    /// with no stored managed session id will not dispatch again. #13648: a
    /// tc key with one is read at tcode by that id on a retry with the same
    /// key: a run there is recorded as dispatched, and only an id with no
    /// run is run, under the same id. With no `project_dir` the key stays
    /// unknown and tcode is not called.
    #[error(
        "handoff `{key}` to {}: outcome_unknown — {detail}; check the target before retrying with a new key",
        target.as_str()
    )]
    OutcomeUnknown {
        key: String,
        target: Target,
        detail: String,
    },
    /// The target took the work but its completion could not be recorded;
    /// the ledger will read `outcome_unknown` for this key.
    #[error(
        "handoff `{key}` reached {} as `{handle}`, but the ledger could not record it: {source}",
        target.as_str()
    )]
    CompletionNotRecorded {
        key: String,
        target: Target,
        handle: String,
        #[source]
        source: Box<HandoffError>,
    },
}

/// The clients a handoff may use.
pub struct Clients<'a> {
    pub tm: &'a dyn TmClient,
    pub tc: &'a dyn TcClient,
    // #12453 M22
    pub architect: &'a dyn ArchitectClient,
}

/// Run one handoff for the instance at `home`.
///
/// What, in order: refuse a stopped instance (#12453) before touching the
/// ledger; then, under the ledger lock: refuse an empty task or bad key;
/// if the key is known, refuse a different target or task, refuse a key
/// with a cancel recorded (#12797), return a
/// dispatched key's handle without dispatching (`replayed`), refuse an open
/// or unknown key as [`HandoffError::OutcomeUnknown`], and retry a failed
/// one; append and sync the intent (no dispatch if that fails); dispatch;
/// append the completion. Only a recorded [`Outcome::Dispatched`] returns
/// `Ok`. #13648: a known tc key with a managed id, failed or unknown, is
/// read at tcode by that id first: a session there is recorded as
/// dispatched (`replayed`, nothing sent); none is retried under the same
/// id; an unreadable tcode is [`HandoffError::Failed`] with nothing written.
/// An unknown key on an instance with no `project_dir` stays
/// [`HandoffError::OutcomeUnknown`], and tcode is not called.
/// Test: `tests::flow_tests` — the whole module;
/// `tests::cancel_tests::a_cancelled_key_never_dispatches_or_replays`,
/// `tests::managed_tests::a_replay_after_a_lost_reply_reads_first_and_runs_once`,
/// `tests::managed_tests::memory_down_refuses_keeps_the_id_and_never_runs_unmanaged`,
/// `tests::restart_tests::an_outcome_unknown_retry_with_no_project_stays_unknown_and_calls_no_tcode`.
pub async fn handoff(
    home: &AssistantHome,
    args: &HandoffArgs,
    clients: Clients<'_>,
) -> Result<HandoffReport, HandoffError> {
    handoff_with_proof(home, args, None, clients).await
}

/// [`handoff`], with the sealed approval proof `ta approve` hands the
/// Architect (#13006).
///
/// What: as [`handoff`], including the stopped-instance refusal (#12453);
/// an Architect dispatch passes `proof` (compact JSON)
/// to [`ArchitectClient::send`] as its own argument. `proof` is never part of
/// `args.task`, so the ledger's key-conflict check compares the text alone
/// and a retry with a fresh proof is no conflict. tm and tc take no proof.
/// Test: `tests::proof_v2_tests::a_retry_carries_a_fresh_proof_and_no_key_conflict`.
pub async fn handoff_with_proof(
    home: &AssistantHome,
    args: &HandoffArgs,
    proof: Option<&str>,
    clients: Clients<'_>,
) -> Result<HandoffReport, HandoffError> {
    // #12453: a stopped instance hands nothing off, before any ledger access.
    if let Some(reason) = crate::lifecycle::refusal(home) {
        return Err(HandoffError::Stopped(reason));
    }
    if args.task.trim().is_empty() {
        return Err(HandoffError::EmptyTask);
    }
    let key = match &args.key {
        Some(key) => validate_key(key)?,
        None => uuid::Uuid::new_v4().to_string(),
    };
    let target = args.target;
    let mut ledger = Ledger::open(&Ledger::path_for(home)).await?;
    // #13648: the tc managed session id; `adopted` when tcode already holds it.
    let (mut managed, mut adopted) = (None, false);
    if let Some(entry) = ledger.entries().remove(&key) {
        if entry.target != target || entry.task != args.task {
            return Err(HandoffError::KeyConflict { key });
        }
        // #12797: a cancel is terminal; no dispatch and no replay after it.
        if entry.cancel_recorded() {
            return Err(HandoffError::Cancelled { key });
        }
        let unknown = match entry.outcome {
            Outcome::Dispatched { handle, tm_session } => {
                return Ok(HandoffReport {
                    key,
                    target,
                    handle,
                    tm_session,
                    replayed: true,
                });
            }
            Outcome::OutcomeUnknown { error } => Some(error),
            Outcome::Failed { .. } => None,
        };
        // #13648: a key keeps its first intent's id; a row with none (written
        // before #13648) keeps the unmanaged path.
        managed = entry.managed_session_id;
        if let Some(id) = &managed {
            // #13648: read first, and it must stay: tcode's `task.run` on a
            // Finished managed session adopts it and starts a SECOND run.
            let failed = |detail| HandoffError::Failed {
                key: key.clone(),
                target,
                detail,
            };
            let project = project_dir(home).map_err(|e| failed(e.to_string()))?;
            // #13648: with no project_dir the read cannot find the run, so an
            // unknown key stays unknown and tcode is not called.
            if let (None, Some(detail)) = (&project, unknown) {
                return Err(HandoffError::OutcomeUnknown {
                    key: key.clone(),
                    target,
                    detail,
                });
            }
            adopted = clients
                .tc
                .session_exists(id, project.as_deref(), &args.task)
                .await
                .map_err(|e| {
                    let (CallError::NotSent(detail) | CallError::Unknown(detail)) = e;
                    failed(detail)
                })?;
        } else if let Some(detail) = unknown {
            return Err(HandoffError::OutcomeUnknown {
                key,
                target,
                detail,
            });
        }
    } else if target == Target::Tc {
        // #13648: minted once per key, before the intent is written.
        managed = Some(uuid::Uuid::new_v4().to_string());
    }
    let result = match (&managed, adopted) {
        // #13648: tcode holds the run already; record it and send nothing.
        (Some(id), true) => Ok((id.clone(), None)),
        _ => {
            ledger.append(LedgerRecord::Intent {
                v: ledger::LEDGER_RECORD_VERSION,
                key: key.clone(),
                at: ledger::now(),
                target,
                task: args.task.clone(),
                managed_session_id: managed.clone(),
            })?;
            dispatch(home, &ledger, &clients, args, proof, managed.as_deref()).await
        }
    };
    // #13648: tcode answered under another id; keep it as the handle.
    if let (Ok((handle, _)), Some(id), false) = (&result, &managed, adopted)
        && handle != id
    {
        tracing::warn!(
            key = %key,
            handle = %handle,
            "tcode answered task.run under another session id than managed session `{id}`; \
             this tcode is too old to honour managed_session_id (#13648)"
        );
    }
    let outcome = match result {
        Ok((handle, tm_session)) => Outcome::Dispatched { handle, tm_session },
        Err(CallError::NotSent(error)) => Outcome::Failed { error },
        Err(CallError::Unknown(error)) => Outcome::OutcomeUnknown { error },
    };
    let recorded = ledger.append(LedgerRecord::Done {
        v: ledger::LEDGER_RECORD_VERSION,
        key: key.clone(),
        at: ledger::now(),
        result: outcome.clone(),
    });
    match (outcome, recorded) {
        (Outcome::Dispatched { handle, tm_session }, Ok(())) => Ok(HandoffReport {
            key,
            target,
            handle,
            tm_session,
            replayed: adopted,
        }),
        (Outcome::Dispatched { handle, .. }, Err(e)) => Err(HandoffError::CompletionNotRecorded {
            key,
            target,
            handle,
            source: Box::new(e),
        }),
        (Outcome::Failed { error }, _) => Err(HandoffError::Failed {
            key,
            target,
            detail: error,
        }),
        (Outcome::OutcomeUnknown { error }, _) => Err(HandoffError::OutcomeUnknown {
            key,
            target,
            detail: error,
        }),
    }
}

/// Send `args.task` to its target; tc carries `managed` (#13648).
async fn dispatch(
    home: &AssistantHome,
    ledger: &Ledger,
    clients: &Clients<'_>,
    args: &HandoffArgs,
    proof: Option<&str>,
    managed: Option<&str>,
) -> Result<(String, Option<TmSessionUse>), CallError> {
    match args.target {
        Target::Tm => dispatch_tm(home, ledger, clients.tm, &args.task).await,
        Target::Tc => {
            let project = project_dir(home).map_err(|e| CallError::NotSent(e.to_string()))?;
            clients
                .tc
                .task_run(&args.task, project.as_deref(), managed)
                .await
                .map(|handle| (handle, None))
        }
        // #12453 M22: `args.task` is the full message `approve` composed.
        // #13006: the proof sealed over exactly that text rides beside it.
        Target::Architect => clients
            .architect
            .send(&architect::sender(home.id()), &args.task, proof)
            .await
            .map(|handle| (handle, None)),
    }
}

/// The tm leg: create, reuse or replace the instance's durable session.
async fn dispatch_tm(
    home: &AssistantHome,
    ledger: &Ledger,
    tm: &dyn TmClient,
    task: &str,
) -> Result<(String, Option<TmSessionUse>), CallError> {
    let repo = || -> Result<PathBuf, CallError> {
        project_dir(home)
            .map(|p| p.unwrap_or_else(|| home.path().to_path_buf()))
            .map_err(|e| CallError::NotSent(e.to_string()))
    };
    let Some(current) = ledger.tm_session() else {
        let id = tm.session_new(&repo()?, task).await?;
        return Ok((id, Some(TmSessionUse::Created)));
    };
    match tm.session_state(&current).await? {
        TmSessionState::Live => {
            tm.session_send(&current, task).await?;
            Ok((current, Some(TmSessionUse::Reused)))
        }
        TmSessionState::Gone { reason } => {
            let id = tm.session_new(&repo()?, task).await?;
            Ok((
                id,
                Some(TmSessionUse::Replaced {
                    previous: current,
                    reason,
                }),
            ))
        }
        TmSessionState::Parked { state } => Err(CallError::NotSent(format!(
            "the instance's tm session `{current}` is {state}; resume it with \
             `tm session resume {current}`, then retry"
        ))),
    }
}

/// The instance's configured project directory, if any.
// #12453: crate-visible so approvals read the same value the dispatch uses.
pub(crate) fn project_dir(home: &AssistantHome) -> Result<Option<PathBuf>, HandoffError> {
    Ok(read_home_config(home)
        .map_err(HandoffError::Config)?
        .and_then(|c| c.project_dir))
}

/// A key must be 1..=[`MAX_KEY_CHARS`] characters with no control character.
/// Test: `tests::flow_tests::keys_are_validated`.
// #12453: crate-visible so a proposal key is checked the same way.
pub(crate) fn validate_key(key: &str) -> Result<String, HandoffError> {
    let chars = key.chars().count();
    if chars == 0 || chars > MAX_KEY_CHARS || key.chars().any(char::is_control) {
        return Err(HandoffError::InvalidKey(format!(
            "it must be 1 to {MAX_KEY_CHARS} characters with no control character"
        )));
    }
    Ok(key.to_string())
}
