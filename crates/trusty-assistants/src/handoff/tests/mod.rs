//! Tests for `ta handoff` (#11650, slice 3c).
//!
//! Why: no test may reach a real tm daemon or tcode. The flow runs against
//! [`FakeTm`] and [`FakeTc`] at the client boundary; the real tc client runs
//! against the crate's in-process mock socket (`crate::uds_mock`).
//! What: the shared fakes and a temp instance home; the tests live in the
//! submodules.
//! Test: this module IS the test surface.

// #12453: approval-gated handoffs.
mod approval_tests;
// #12453 M22: the Architect target.
// #14492: one post per answer, whatever happens to the reply file.
mod architect_answers_tests;
mod architect_tests;
// #14492: the Architect's files, made up; the ask tests use them too.
pub(crate) mod architect_folder_tests;
// #14492: the record of sent messages and its listing.
mod architect_requests_tests;
mod args_tests;
// #12797: `--cancel`, once, recorded before and after the call.
mod cancel_tests;
mod client_tests;
// #13350: declining a pending proposal.
mod decline_tests;
mod flow_tests;
// See #12453: a tm or tc proposal binds only an isolated project_dir.
mod isolation_tests;
mod ledger_tests;
// #12797: the finished-handoff turn, once, recorded before and after the post.
mod notify_tests;
// #13004: the approval proof and the presence gate.
mod proof_tests;
// #13006: proof v2 — the binding, the transport and the published vectors.
mod proof_v2_tests;
// #12797: `--status` / `--result`, read-only.
mod status_tests;
// #13006: `ta handoff verify` and its nonce store.
mod verify_cmd_tests;
// #13648: the tc managed session id, stored before dispatch.
mod managed_tests;
// #13648: a tc handoff across a tcode restart with another boot project.
mod restart_tests;

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use trusty_common::presence_local::{Authenticator, PresenceOutcome};

use super::approval_gate::{EnvLookup, GateError, KeySource, OwnerLookup, PresenceGate};
use super::proof::{NonceSource, ProofKey, UrandomNonces};
use super::{ArchitectClient, CallError, TcClient, TmClient, TmSessionState};
use crate::assistants::{AssistantHome, AssistantInstanceId};

/// The HMAC key every test gate seals with.
pub(super) const TEST_KEY: [u8; 32] = [7; 32];

/// The clock every test gate reads, Unix seconds.
pub(super) const NOW: i64 = 1_800_000_000;

/// A presence check that answers one outcome and records every prompt.
// #13321: shared with `crate::ask::tests::approved_write_tests`.
pub(crate) struct FakePresence {
    outcome: PresenceOutcome,
    asked: Mutex<Vec<String>>,
}

impl Authenticator for FakePresence {
    fn authenticate(&self, reason: &str) -> PresenceOutcome {
        self.asked.lock().expect("asked").push(reason.to_string());
        self.outcome.clone()
    }
}

/// A key source that answers [`TEST_KEY`], or fails like a locked Keychain.
pub(crate) struct FakeKeys {
    pub fail: bool,
}

impl KeySource for FakeKeys {
    fn load_or_create(&self) -> Result<ProofKey, GateError> {
        if self.fail {
            return Err(GateError::Key("the Keychain is locked".into()));
        }
        Ok(ProofKey::from_bytes(TEST_KEY))
    }
}

/// Everything a [`PresenceGate`] borrows, owned, with no real prompt,
/// account lookup, Keychain, SSH reading or clock.
pub(crate) struct TestGate {
    pub presence: FakePresence,
    /// #13004: the approver's account, in place of the passwd lookup.
    pub owner: Box<OwnerLookup>,
    pub keys: FakeKeys,
    pub nonces: Box<dyn NonceSource + Sync>,
    vars: Arc<Mutex<HashMap<String, String>>>,
    // #13004: a named type (clippy::type_complexity).
    env: Box<EnvLookup>,
    clock: Box<dyn Fn() -> i64 + Sync>,
    show: Box<dyn Fn(&str) + Sync>,
    shown: Arc<Mutex<Vec<String>>>,
}

impl TestGate {
    /// A gate whose presence check answers `outcome`; the account `owner`,
    /// no environment variable set, the clock at [`NOW`], the real nonce
    /// source.
    pub fn new(outcome: PresenceOutcome) -> Self {
        let vars = Arc::new(Mutex::new(HashMap::<String, String>::new()));
        let read = Arc::clone(&vars);
        let shown = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&shown);
        Self {
            presence: FakePresence {
                outcome,
                asked: Mutex::new(Vec::new()),
            },
            owner: Box::new(|| Ok("owner".to_string())),
            keys: FakeKeys { fail: false },
            nonces: Box::new(UrandomNonces),
            vars,
            env: Box::new(move |name: &str| {
                read.lock().expect("vars").get(name).map(OsString::from)
            }),
            clock: Box::new(|| NOW),
            show: Box::new(move |line: &str| {
                sink.lock().expect("shown").push(line.to_string());
            }),
            shown,
        }
    }

    /// A gate whose presence check grants.
    pub fn granted() -> Self {
        Self::new(PresenceOutcome::Granted)
    }

    /// Set (`Some`) or unset (`None`) one environment variable the gate reads.
    pub fn set_var(&self, name: &str, value: Option<&str>) {
        let mut vars = self.vars.lock().expect("vars");
        match value {
            Some(value) => vars.insert(name.to_string(), value.to_string()),
            None => vars.remove(name),
        };
    }

    /// The gate itself.
    pub fn gate(&self) -> PresenceGate<'_> {
        PresenceGate {
            presence: &self.presence,
            owner: &*self.owner,
            keys: &self.keys,
            nonces: &*self.nonces,
            env: &*self.env,
            clock: &*self.clock,
            show: &*self.show,
        }
    }

    /// Every prompt text the presence check was asked with.
    pub fn asked(&self) -> Vec<String> {
        self.presence.asked.lock().expect("asked").clone()
    }

    /// Every line shown to the owner.
    pub fn shown(&self) -> Vec<String> {
        self.shown.lock().expect("shown").clone()
    }
}

/// One call a fake saw, with its exact arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Seen {
    New {
        repo: PathBuf,
        task: String,
    },
    State {
        id: String,
    },
    Send {
        id: String,
        text: String,
    },
    Run {
        task: String,
        project: Option<PathBuf>,
    },
}

/// A tm that mints `tm-1`, `tm-2`, … and reports states from a map.
#[derive(Default)]
pub(crate) struct FakeTm {
    pub seen: Mutex<Vec<Seen>>,
    pub states: Mutex<HashMap<String, TmSessionState>>,
    /// Queued failures for the next `session_new` / `session_send`.
    pub fail_new: Mutex<VecDeque<CallError>>,
    pub fail_send: Mutex<VecDeque<CallError>>,
}

impl FakeTm {
    pub fn seen(&self) -> Vec<Seen> {
        self.seen.lock().expect("seen").clone()
    }

    pub fn set_state(&self, id: &str, state: TmSessionState) {
        self.states
            .lock()
            .expect("states")
            .insert(id.to_string(), state);
    }
}

#[async_trait]
impl TmClient for FakeTm {
    async fn session_new(&self, repo: &Path, task: &str) -> Result<String, CallError> {
        self.seen.lock().expect("seen").push(Seen::New {
            repo: repo.to_path_buf(),
            task: task.to_string(),
        });
        if let Some(e) = self.fail_new.lock().expect("fail").pop_front() {
            return Err(e);
        }
        let mut states = self.states.lock().expect("states");
        let id = format!("tm-{}", states.len() + 1);
        states.insert(id.clone(), TmSessionState::Live);
        Ok(id)
    }

    async fn session_state(&self, id: &str) -> Result<TmSessionState, CallError> {
        self.seen
            .lock()
            .expect("seen")
            .push(Seen::State { id: id.to_string() });
        Ok(self
            .states
            .lock()
            .expect("states")
            .get(id)
            .cloned()
            .unwrap_or(TmSessionState::Gone {
                reason: format!("session not found: {id}"),
            }))
    }

    async fn session_send(&self, id: &str, text: &str) -> Result<(), CallError> {
        self.seen.lock().expect("seen").push(Seen::Send {
            id: id.to_string(),
            text: text.to_string(),
        });
        match self.fail_send.lock().expect("fail").pop_front() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

/// A tc whose `task.run` answers `tc-<n>`, after an optional delay, or a
/// queued failure.
///
/// #13648: `echo` answers the managed id instead, as tcode does. A run under
/// a managed id is held in `sessions` unless its queued failure is
/// `NotSent` (refused), so an `Unknown` failure is an accepted run whose
/// reply was lost. `log` keeps `run:<id>` and `lookup:<id>` in call order.
#[derive(Default)]
pub(crate) struct FakeTc {
    pub seen: Mutex<Vec<Seen>>,
    pub fail: Mutex<VecDeque<CallError>>,
    pub delay: Option<Duration>,
    pub echo: bool,
    pub sessions: Mutex<std::collections::HashSet<String>>,
    pub lookup_fail: Mutex<VecDeque<CallError>>,
    pub log: Mutex<Vec<String>>,
    /// #13648: a file read at each `task.run`, to see what was on disk then.
    pub peek: Option<PathBuf>,
    pub peeked: Mutex<Vec<String>>,
}

impl FakeTc {
    pub fn seen(&self) -> Vec<Seen> {
        self.seen.lock().expect("seen").clone()
    }

    pub fn fail_next(&self, e: CallError) {
        self.fail.lock().expect("fail").push_back(e);
    }

    /// #13648: every `run:<managed id or ->` and `lookup:<id>`, in order.
    pub fn log(&self) -> Vec<String> {
        self.log.lock().expect("log").clone()
    }
}

#[async_trait]
impl TcClient for FakeTc {
    async fn task_run(
        &self,
        task: &str,
        project: Option<&Path>,
        managed_session_id: Option<&str>,
    ) -> Result<String, CallError> {
        let n = {
            let mut seen = self.seen.lock().expect("seen");
            seen.push(Seen::Run {
                task: task.to_string(),
                project: project.map(Path::to_path_buf),
            });
            seen.len()
        };
        self.log
            .lock()
            .expect("log")
            .push(format!("run:{}", managed_session_id.unwrap_or("-")));
        if let Some(path) = &self.peek {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            self.peeked.lock().expect("peeked").push(text);
        }
        if let Some(delay) = self.delay {
            tokio::time::sleep(delay).await;
        }
        let fail = self.fail.lock().expect("fail").pop_front();
        if let Some(id) = managed_session_id
            && !matches!(fail, Some(CallError::NotSent(_)))
        {
            self.sessions
                .lock()
                .expect("sessions")
                .insert(id.to_string());
        }
        match (fail, managed_session_id) {
            (Some(e), _) => Err(e),
            (None, Some(id)) if self.echo => Ok(id.to_string()),
            (None, _) => Ok(format!("tc-{n}")),
        }
    }

    async fn session_exists(
        &self,
        id: &str,
        _project: Option<&Path>,
        _task: &str,
    ) -> Result<bool, CallError> {
        self.log.lock().expect("log").push(format!("lookup:{id}"));
        if let Some(e) = self.lookup_fail.lock().expect("fail").pop_front() {
            return Err(e);
        }
        Ok(self.sessions.lock().expect("sessions").contains(id))
    }
}

/// An Architect that answers `arch-<n>`, or a queued failure; it records
/// every `(sender, text)` it was sent, failed or not, and (#13006) the
/// `proof` argument of each send in the same order.
#[derive(Default)]
pub(crate) struct FakeArchitect {
    pub seen: Mutex<Vec<(String, String)>>,
    pub proofs: Mutex<Vec<Option<String>>>,
    pub fail: Mutex<VecDeque<CallError>>,
}

impl FakeArchitect {
    pub fn seen(&self) -> Vec<(String, String)> {
        self.seen.lock().expect("seen").clone()
    }

    /// The `proof` argument of every send, in order.
    pub fn proofs(&self) -> Vec<Option<String>> {
        self.proofs.lock().expect("proofs").clone()
    }

    pub fn fail_next(&self, e: CallError) {
        self.fail.lock().expect("fail").push_back(e);
    }
}

#[async_trait]
impl ArchitectClient for FakeArchitect {
    async fn send(
        &self,
        sender: &str,
        text: &str,
        proof: Option<&str>,
    ) -> Result<String, CallError> {
        let n = {
            let mut seen = self.seen.lock().expect("seen");
            seen.push((sender.to_string(), text.to_string()));
            self.proofs
                .lock()
                .expect("proofs")
                .push(proof.map(str::to_string));
            seen.len()
        };
        match self.fail.lock().expect("fail").pop_front() {
            Some(e) => Err(e),
            None => Ok(format!("arch-{n}")),
        }
    }
}

/// A temp instance home `izzie` that exists on disk, with no config.
pub(super) fn home() -> (tempfile::TempDir, AssistantHome) {
    let root = tempfile::tempdir().expect("tempdir");
    let id = AssistantInstanceId::new("izzie").expect("id");
    let home = AssistantHome::under(root.path(), id);
    std::fs::create_dir_all(home.path()).expect("home dir");
    (root, home)
}

/// [`home`] with its `project_dir` at a fresh directory, never tcode's boot
/// one (#13648).
pub(super) fn project_home() -> (tempfile::TempDir, tempfile::TempDir, AssistantHome) {
    let (root, home) = home();
    let project = tempfile::tempdir().expect("project");
    let body = format!(
        "id = \"assistant\"\nproject_dir = \"{}\"\n",
        project.path().display()
    );
    std::fs::write(home.config_path(), body).expect("config");
    (root, project, home)
}
