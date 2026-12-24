//! The router, the bind, and the serve loop of the on-demand socket.
//!
//! Why: owner rulings 28 and 31 — the socket spawns on first call, exits when
//! idle, and is no daemon. Ruling 32 — the bind, the peer check and the idle
//! loop are trusty-common's, not hand-rolled here.
//! What: [`State`] (settings, index, backend factory), [`build_router`]
//! (each `secrets.*` method on the blocking pool under its deadline and an
//! admission cap, errors folded to fixed text), and [`serve`]: `prepare_socket_dir` (0700) →
//! `bind_singleton_hardened` (0600, refuses a live owner) →
//! `serve_until_idle` (every connection uid-checked by `handle_connection`
//! before a byte is read) → unlink the socket → drop the listener.
//! Test: `server_tests.rs` — round trips, `server_exits_when_idle_and_removes_its_socket`,
//! `server_second_instance_is_refused_and_the_first_keeps_serving`,
//! `server_bind_failure_is_reported_and_the_occupant_kept`.

use std::ffi::OsString;
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::Semaphore;
use trusty_common::uds::server::{
    IdleTracker, RpcRouter, RpcServeOptions, ServeExit as UdsServeExit, request_peer_pid,
    serve_until_idle,
};
use trusty_common::uds::{bind_singleton_hardened, prepare_socket_dir};

use super::agents_flag;
use super::audit::AuditSink;
use super::bridge;
use super::deadline::{BODY_GRACE, request_deadline};
use super::doctor;
use super::errors::ErrorKind;
use super::exec;
use super::grant::GrantRegistry;
use super::methods::{self, Caller, MethodFn};
use super::remote;
use super::sandbox::{self, SandboxEnv};
use super::settings::ServerSettings;
use super::ticket::TicketStore;
use super::ticket_methods;
use super::unlock;
use crate::api::methods::method;
use crate::api::{BackendId, SecretValue, SecretsError};
use crate::store::config::{MachineSecretsConfig, load_machine_at};
use crate::store::timeout_note::TimeoutNote;
use crate::store::{
    HeldKeychain, KEYCHAIN_COMPILED, NamesIndex, SecretBackend, SecretCache, cli_backends,
    open_backend, open_backend_at_in, platform,
};

/// Maps a configured backend id to an implementation.
///
/// Why: production opens the real Keychain through S1's `open_backend`;
/// tests inject S1's `MemoryBackend` so no test touches the OS keychain.
pub type BackendFactory =
    Arc<dyn Fn(&BackendId) -> Result<Arc<dyn SecretBackend>, SecretsError> + Send + Sync>;

/// S1's [`open_backend`]: CLI backends read the machine config under
/// `$HOME` and get no token overlay. The binary uses [`backends_for`].
pub fn default_backends() -> BackendFactory {
    Arc::new(open_backend)
}

/// The production factory for a server with `settings` (#7519).
///
/// Why: a CLI backend must write its template files where the startup
/// sweep looks and get the service-account token the binary took out of its
/// own environment. Ruling 74: whether it opens at all, and which `op` runs,
/// is the account's own machine config's to say, never a file the spawner
/// chose through `--machine-config` or `$HOME`. #7524 P2-M2: nor the
/// spawner's `PATH`; `op` comes from the pin or the fixed system directories.
/// What: `backends_with` on `account_machine_config`, the file #7524
/// reads `file` consent from, and the production 1Password directories; with
/// no account home, every CLI backend is off. #9793: `sandbox` is what the
/// binary read at start, the same value it gives [`StartEnv`], so the
/// factory and the server agree on whose machine config enables a backend.
/// Test: `server_onepassword_enablement_ignores_a_spawner_chosen_machine_config`,
/// `server_onepassword_is_off_when_the_account_config_is_unreadable`.
pub fn backends_for(
    settings: &ServerSettings,
    sandbox: &SandboxEnv,
    onepassword_token: Option<SecretValue>,
) -> BackendFactory {
    backends_with(
        account_machine_config(sandbox),
        settings,
        onepassword_token,
        crate::store::program::onepassword_dirs(),
    )
}

/// [`backends_for`] with the account's machine config given.
///
/// What: a CLI backend opens through `open_backend_at_in` with
/// `account_config`, [`ServerSettings::template_root`], `onepassword_token`
/// and `op_dirs`, the directories searched for `op` when the account
/// config pins no `program` (#7524 P2-M2), only when [`account_machine`]
/// enables it; else [`SecretsError::BackendNotEnabled`].
/// The file is read on each open, so a change is seen on the next request.
/// `keychain` and `file` open through [`open_local`].
/// Test: `server_backends_for_opens_onepassword_only_when_enabled`,
/// `server_onepassword_enablement_ignores_a_spawner_chosen_machine_config`,
/// `server_onepassword_is_off_when_the_account_config_is_unreadable`.
pub(crate) fn backends_with(
    account_config: Option<PathBuf>,
    settings: &ServerSettings,
    onepassword_token: Option<SecretValue>,
    op_dirs: Vec<PathBuf>,
) -> BackendFactory {
    let template_root = settings.template_root.clone();
    Arc::new(move |id: &BackendId| {
        if !cli_backends().contains(id) {
            return open_local(id, KEYCHAIN_COMPILED);
        }
        // #7519: ruling 74 — `settings.machine_config` is the spawner's to
        // choose, so only the account's own file enables a CLI backend or
        // pins its `program`; a missing or unreadable one leaves it off.
        let config = account_config
            .as_deref()
            .filter(|path| account_machine(Some(path)).is_some_and(|machine| machine.enables(id)));
        let Some(config) = config else {
            return Err(SecretsError::BackendNotEnabled {
                backend: id.to_string(),
            });
        };
        open_backend_at_in(
            id,
            config,
            &template_root,
            onepassword_token.clone(),
            &op_dirs,
        )
    })
}

/// [`open_backend`] for a backend that is not CLI-backed, refusing
/// `keychain` on a build that links no Keychain (#7519 P4).
///
/// Why: A4 — off macOS `KeychainBackend` opens but fails every call, so
/// doctor read a healthy Keychain row on a Linux host with no Keychain.
/// What: `keychain` without `keychain_compiled` is
/// [`SecretsError::UnknownBackend`], the error each of its calls returned;
/// anything else is [`open_backend`].
/// Test: `doctor_keychain_row_is_not_compiled_without_a_keychain`.
pub(crate) fn open_local(
    id: &BackendId,
    keychain_compiled: bool,
) -> Result<Arc<dyn SecretBackend>, SecretsError> {
    if id.as_str() == BackendId::KEYCHAIN && !keychain_compiled {
        return Err(SecretsError::UnknownBackend {
            backend: id.to_string(),
        });
    }
    open_backend(id)
}

/// What the binary read from its own environment at start (#7519 P4).
///
/// Why: A10 — the binary takes the 1Password service-account token out of
/// its environment before any thread starts and hands it to the factory;
/// doctor may report only that it was there (#7519).
/// What: the token's presence, never its value, and the `PATH` doctor's
/// tool detection searches (DOC-74 §7), so `Debug` carries no secret.
/// Test: `doctor_reports_token_presence_and_never_the_token`,
/// `doctor_detects_unsupported_tools_on_the_start_path_without_running_them`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct StartEnv {
    /// Whether `OP_SERVICE_ACCOUNT_TOKEN` was set and non-empty at start.
    pub onepassword_token: bool,
    /// The `PATH` the binary read at start; only its absolute entries are
    /// searched.
    pub search_path: Option<OsString>,
    /// The sandbox variables the binary read at start (#9793); the default
    /// is not sandboxed.
    pub(crate) sandbox: SandboxEnv,
}

impl StartEnv {
    /// This environment with the 1Password token's presence set.
    pub fn with_onepassword_token(mut self, present: bool) -> Self {
        self.onepassword_token = present;
        self
    }

    /// This environment with the `PATH` read at start.
    pub fn with_search_path(mut self, path: Option<OsString>) -> Self {
        self.search_path = path;
        self
    }

    /// This environment with the sandbox variables read at start (#9793).
    pub fn with_sandbox(mut self, sandbox: SandboxEnv) -> Self {
        self.sandbox = sandbox;
        self
    }
}

/// The account's own machine config: `MACHINE_CONFIG_SUBPATH` under
/// `platform::account_home_dir`, or `None` when that home is unknown.
///
/// Why: #7524 H1 and ruling 74 — `--machine-config` and `$HOME` are the
/// spawner's to set; this path is not. #9793: in a sandbox the sandbox
/// home's file stands in, so consent, enablement and doctor agree.
/// Test: `server_file_consent_defaults_to_the_account_home_config`,
/// `sandbox_consent_is_none_when_home_is_the_account_home`.
// #9793: `sandbox` is given, never read from the process environment.
fn account_machine_config(sandbox: &SandboxEnv) -> Option<PathBuf> {
    let account_home = platform::account_home_dir().ok();
    sandbox::file_consent_config_for(sandbox, account_home.as_deref())
}

/// The account machine config at `path`, if it is given and loads.
///
/// What: a missing path, a missing or unreadable file, or a parse failure
/// is `None`, so a caller that reads enablement from it fails closed.
pub(crate) fn account_machine(path: Option<&Path>) -> Option<MachineSecretsConfig> {
    path.and_then(|path| load_machine_at(path).ok().flatten())
}

/// What every handler shares.
///
/// What: the settings, the names-only index rooted at
/// [`ServerSettings::index_root`], the backend factory, the audit log at
/// [`ServerSettings::audit_log`] (#4567), whether this server acts as a
/// Keychain build (#7524), and the account's own machine config, the one
/// file that may consent to `file` writes there (#7524 H1), and the
/// in-memory exec-grant registry (#9070), and the session's value cache
/// (#7520). `Debug` shows settings, the index root and the cache's entry
/// count only.
#[non_exhaustive]
pub struct State {
    /// Paths and the idle window.
    pub settings: ServerSettings,
    /// The names-only index.
    pub index: NamesIndex,
    /// Backend id → implementation.
    pub backends: BackendFactory,
    /// The credential access audit log.
    // #10386: shared, so a store's deny-change hook can append to it.
    pub(crate) audit: Arc<AuditSink>,
    /// Whether this build links a Keychain, for the `file` posture checks.
    // #7524: a field, not the constant, so tests can act as either build.
    pub(crate) keychain_compiled: bool,
    /// The machine config whose `default_backend: file` consents to value
    /// writes into `file` on a Keychain build; `None` refuses them. #7519:
    /// also the one whose enabled CLI backends the delete sweep reaches.
    // #7524 H1: from the password database, never `--machine-config` or
    // `$HOME`; a crate-private field so only tests can aim it elsewhere.
    pub(crate) file_consent_config: Option<PathBuf>,
    /// What the binary read from its environment at start (#7519 P4).
    pub(crate) start: StartEnv,
    /// Replaces every method's deadline; tests only (#7524 P2-M1).
    pub(crate) deadline_override: Option<Duration>,
    /// Replaces [`MAX_BLOCKING_CALLS`]; tests only (#9572).
    pub(crate) admission_cap_override: Option<usize>,
    /// Raised when [`serve_state`] ends, by return or drop; every method
    /// body's CLI calls watch it (#9572).
    pub(crate) cancel: Arc<AtomicBool>,
    /// The exec grants `secrets.grant` mints and `secrets.resolve` checks.
    // #9070: memory only (Architect ruling 2026-10-10); a crate-private field
    // so tests can give it a fake process table and clock.
    pub(crate) grants: Arc<GrantRegistry>,
    /// The session's cache of CLI-backed values `secrets.resolve` read.
    // #7520: lives and dies with this server; set, delete and copy evict.
    pub(crate) cache: Arc<SecretCache>,
    /// Whether `TRUSTY_SANDBOX` was exactly `1` at start; only `file` opens.
    // #9793: rulings Q2, Q6 — no Keychain and no CLI backend in a sandbox.
    pub(crate) sandboxed: bool,
    /// Whether the sandbox consent override is active: the flag and every
    /// other signal agreed (`sandbox_consent_config`).
    // #9793: the delete sweep skips refused backends only when this holds;
    // with the flag but no override (Q3) the real Keychain is in play, so a
    // refused backend fails the delete closed.
    pub(crate) sandbox_override: bool,
    /// Replaces the account-config sync-target opener; tests only (#9069).
    pub(crate) sync_targets: Option<super::sync_target::SyncTargetFactory>,
    /// Reads one named Keychain item for a named copy (#10998).
    // The OS read; tests give a fake so none touches the Keychain.
    pub(crate) keychain_item_read: crate::store::keychain_item::ItemRead,
    /// The Architect launch-record directory under the account's home;
    /// `None` grants no Architect exemption.
    // #10459 P1: from the password database, never `$HOME`, so a spawner
    // cannot point the check at records it wrote; tests aim it at a temp dir.
    pub(crate) architect_records: Option<PathBuf>,
    /// The main-thread tickets `secrets.ticket.mint` stores (#10459 PR1).
    // Memory only (DOC-86 §2); tests give it a fake clock.
    pub(crate) tickets: Arc<TicketStore>,
    /// The cargo bin directory a minting `tm` must run from; `None` mints
    /// nothing. #10459 PR1: from the password database, like
    /// `architect_records`.
    pub(crate) tm_bin_dir: Option<PathBuf>,
    /// Running `secrets.migrate` bodies; the idle exit waits for them.
    // #12479: see `migrate::keeps_serving`.
    pub(crate) migrating: Arc<AtomicUsize>,
    /// Where the unlock grant hears of system sleep (#10524).
    // Tests give a fake, so none registers with the OS.
    pub(crate) power: Arc<dyn super::power::PowerSource>,
    /// How often an unlock grant's sentinel checks it (#10524).
    pub(crate) grant_tick: Duration,
}

impl State {
    /// State for `settings`, opening backends through `backends`.
    ///
    /// What: the file consent config is `MACHINE_CONFIG_SUBPATH` under
    /// `platform::account_home_dir`; `None` when that home is unknown.
    /// #9793: [`State::new_in`] with no sandbox; the library never reads the
    /// process environment for it, [`State::with_start`] takes it from the
    /// binary's [`StartEnv`].
    /// Test: `server_file_consent_defaults_to_the_account_home_config`,
    /// `state_takes_the_sandbox_from_start_env_and_new_is_never_sandboxed`.
    pub fn new(settings: ServerSettings, backends: BackendFactory) -> Self {
        let account_home = platform::account_home_dir().ok();
        Self::new_in(
            settings,
            backends,
            &SandboxEnv::default(),
            account_home.as_deref(),
        )
    }

    /// [`State::new_in`] over `start`'s sandbox variables, keeping `start`.
    ///
    /// Why: #9793 — the sandbox decision is the binary's, read once beside
    /// `PATH` and the token, and reaches the server only through here.
    /// What: sandbox and consent from `start.sandbox`; `start` is what
    /// `secrets.doctor` reports.
    /// Test: `state_takes_the_sandbox_from_start_env_and_new_is_never_sandboxed`.
    pub(crate) fn with_start(
        settings: ServerSettings,
        backends: BackendFactory,
        start: StartEnv,
        account_home: Option<&Path>,
    ) -> Self {
        let mut state = Self::new_in(settings, backends, &start.sandbox, account_home);
        state.start = start;
        state
    }

    /// [`State::new`] with the sandbox variables and account home given.
    ///
    /// Why: #9793 — tests drive the sandbox decision without touching the
    /// process environment or the password database.
    /// What: consent is [`sandbox::file_consent_config_for`]; the server is
    /// sandboxed when `sandbox`'s flag is set, whatever `HOME` says (Q3).
    /// Test: `server_set_into_file_is_allowed_under_the_sandbox_flag`,
    /// `sandbox_flag_with_the_real_home_still_refuses_the_keychain`.
    pub(crate) fn new_in(
        settings: ServerSettings,
        backends: BackendFactory,
        sandbox: &SandboxEnv,
        account_home: Option<&Path>,
    ) -> Self {
        let index = NamesIndex::at(&settings.index_root);
        let audit = Arc::new(AuditSink::new(
            settings.audit_log.clone(),
            settings.audit_max_bytes,
        ));
        // #7520 S2: entries answer for at most the configured max age.
        let cache = Arc::new(SecretCache::new(settings.cache_max_age));
        Self {
            settings,
            index,
            backends,
            audit,
            keychain_compiled: KEYCHAIN_COMPILED,
            // #7524 H1: resolved once; a lookup failure refuses `file` writes.
            file_consent_config: sandbox::file_consent_config_for(sandbox, account_home),
            start: StartEnv::default(),
            deadline_override: None,
            admission_cap_override: None,
            cancel: Arc::new(AtomicBool::new(false)),
            grants: Arc::new(GrantRegistry::os_default()),
            cache,
            sandboxed: sandbox.flag_set(),
            sandbox_override: sandbox::sandbox_consent_config(sandbox, account_home).is_some(),
            sync_targets: None,
            keychain_item_read: crate::store::keychain_item::os_read,
            architect_records: super::architect::records_dir(account_home),
            tickets: Arc::new(TicketStore::os_default()),
            tm_bin_dir: super::ticket_checks::tm_bin_dir(account_home),
            power: Arc::new(super::power::OsPower),
            grant_tick: super::unlock::SENTINEL_TICK,
            migrating: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Open backend `id` through the factory.
    ///
    /// Why: #9793, rulings Q2 and Q6 — a sandboxed server never opens the
    /// login Keychain or a CLI backend, for any operation; every open goes
    /// through here so one check covers them all.
    /// What: when `sandboxed`, any id but `file` is
    /// [`SecretsError::BackendNotEnabled`] and the factory is not called;
    /// otherwise the factory's answer.
    /// Test: `server_keychain_is_never_opened_under_the_sandbox_flag`,
    /// `server_sandbox_flag_does_not_enable_cli_backends`.
    pub(crate) fn open(&self, id: &BackendId) -> Result<Arc<dyn SecretBackend>, SecretsError> {
        // #9793: refused before the factory, so nothing is opened or probed.
        if self.sandboxed && !sandbox::opens_in_sandbox(id) {
            return Err(SecretsError::BackendNotEnabled {
                backend: id.to_string(),
            });
        }
        let backend = (self.backends)(id)?;
        // #10524: Keychain reads answer from the unlock grant's held blob.
        if id.as_str() == BackendId::KEYCHAIN {
            return Ok(Arc::new(HeldKeychain::new(
                backend,
                Arc::clone(&self.cache),
            )));
        }
        Ok(backend)
    }

    /// The whole-operation deadline for one request of `name`.
    fn deadline_for(&self, name: &str) -> Duration {
        self.deadline_override
            .unwrap_or_else(|| request_deadline(name))
    }

    /// How many method bodies may run at once (#9572).
    fn admission_cap(&self) -> usize {
        self.admission_cap_override.unwrap_or(MAX_BLOCKING_CALLS)
    }
}

impl fmt::Debug for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("State")
            .field("settings", &self.settings)
            .field("index_root", &self.index.root())
            // #7520 AC3: the cache's `Debug` is its entry count only.
            .field("cache", &self.cache)
            .finish_non_exhaustive()
    }
}

/// How many method bodies may run on the blocking pool at once (#9572).
///
/// Why: a backend call that never returns (a file backend on a hung mount)
/// keeps its blocking-pool thread forever; no thread can be cancelled. With
/// no cap, each such request adds a thread, up to tokio's default pool of
/// 512, and later requests wait for the pool.
/// What: the router takes one permit before it spawns a body and moves the
/// permit into the body's closure, so a permit comes back only when its
/// thread finishes. At most this many threads are ever stuck; a request
/// that waits for a permit past its deadline answers
/// [`ErrorKind::DeadlineExceeded`].
/// Test: `server_stuck_backend_calls_do_not_starve_a_later_request`,
/// `server_timed_out_request_keeps_its_permit_until_its_call_returns`.
pub(crate) const MAX_BLOCKING_CALLS: usize = 64;

/// Every method this socket serves, with its body.
pub(crate) const METHODS: [(&str, MethodFn); 19] = [
    (method::SCOPES, methods::scopes),
    (method::LIST, methods::list),
    (method::SET, methods::set),
    (method::DELETE, methods::delete),
    (method::COPY, methods::copy),
    (doctor::DOCTOR, doctor::doctor),
    // #9070: S8 slice 2, the exec-grant methods.
    (method::GRANT, exec::grant),
    (method::RESOLVE, exec::resolve),
    (method::REVOKE, exec::revoke),
    // #9070: S8 slice 3, the agents flag.
    (method::SET_AGENTS_MAY_USE, agents_flag::set_agents_may_use),
    // #10459 PR1: main-thread tickets (DOC-86 §2).
    (method::TICKET_MINT, ticket_methods::mint),
    (method::TICKET_VOID, ticket_methods::void),
    (method::TICKET_PENDING, ticket_methods::pending),
    // #11464 D3a: the remote gate's one entry.
    (method::GATE, remote::gate),
    // #10524: the 8 h unlock grant.
    (method::UNLOCK, unlock::unlock),
    (method::LOCK, unlock::lock),
    // #10524: the vault blob migration.
    (method::MIGRATE, super::migrate::migrate),
    // #14103: vault organization (design §2.9).
    (method::VAULT_PREVIEW, super::vault_org::vault_preview),
    (method::VAULT_APPLY, super::vault_org::vault_apply),
];

/// The `secrets.*` router over `state`.
///
/// Why: registering each method as `typed::<Value, Value>` means the router's
/// own decode — `params do not decode: {e}` — can never fail; decoding
/// happens in the method body, which drops the serde message.
/// What: each call runs its body on tokio's blocking pool; an `Err` becomes
/// [`ErrorKind::to_rpc`] for that method, and a body that panics becomes
/// [`ErrorKind::Internal`]. #7524 P2-M1: the request's deadline starts when
/// the call arrives and is set on the body's thread, so every CLI call the
/// body makes is bounded by it (`store::deadline`). #9572: every method
/// shares one admission semaphore of [`State::admission_cap`] permits; see
/// [`run_blocking_noted`]. #9070: the request's peer pid is read here, in the
/// handler's own task, because `request_peer_pid`'s task-local does not
/// cross onto the blocking pool; it reaches the body as a [`Caller`].
/// Test: `server_error_text_is_fixed_per_method_and_kind`,
/// `resolve_without_grant_returns_no_value_and_one_deny_record`,
/// `server_request_past_its_deadline_is_a_definite_error_and_commits_nothing`,
/// `server_stuck_backend_calls_do_not_starve_a_later_request`.
pub(crate) fn build_router(state: Arc<State>) -> RpcRouter {
    let admission = Arc::new(Semaphore::new(state.admission_cap()));
    METHODS
        .into_iter()
        // #9066: the console bridge's entries share the admission cap.
        .chain(bridge::METHODS)
        .fold(RpcRouter::new(), |router, (name, body)| {
            let state = Arc::clone(&state);
            let admission = Arc::clone(&admission);
            router.typed::<Value, Value, _, _>(name, move |params| {
                let state = Arc::clone(&state);
                let admission = Arc::clone(&admission);
                async move {
                    // #9070: read in the handler's task, before the body
                    // moves to the blocking pool where the task-local is gone.
                    let caller = Caller::new(request_peer_pid());
                    // #7524 P2-M1: one deadline for the whole request.
                    let deadline = Instant::now() + state.deadline_for(name);
                    // #9066: a bridged call answers as its direct method.
                    let reply_as = crate::api::bridge::direct_method(name).unwrap_or(name);
                    // #11215: a time-out reply names its wait or refusal.
                    let (result, note) =
                        run_blocking_noted(state, admission, deadline, body, caller, params).await;
                    result.map_err(|kind| kind.to_rpc_noted(reply_as, note.as_ref()))
                }
            })
        })
}

/// Run `body` on the blocking pool under `deadline` and one admission permit.
///
/// Why: #9572 — the router awaited the body with no bound, so a backend call
/// that never returns held its request forever, and nothing capped how many
/// threads such calls could hold.
/// What: waits for a permit from `admission` until `deadline`, then spawns
/// the body with the permit moved into its closure, and waits for it until
/// `deadline` plus [`BODY_GRACE`], so a body that stops at the deadline still
/// gives its own answer. A permit granted at or past the deadline starts no
/// body. Past either wait the answer is
/// [`ErrorKind::DeadlineExceeded`]; a closed semaphore or a panicking body
/// is [`ErrorKind::Internal`]. Neither is ever a success. #9572: the body
/// runs under [`State::cancel`] too, so its CLI calls end when the server does.
/// Test: `server_stuck_backend_calls_do_not_starve_a_later_request`,
/// `server_timed_out_request_keeps_its_permit_until_its_call_returns`,
/// `server_closed_admission_is_internal_and_never_runs_the_body`,
/// `server_request_admitted_past_its_deadline_never_runs_the_body`.
// #11215: the router calls `run_blocking_noted`; this form is the tests'.
#[cfg(test)]
pub(crate) async fn run_blocking(
    state: Arc<State>,
    admission: Arc<Semaphore>,
    deadline: Instant,
    body: MethodFn,
    caller: Caller,
    params: Value,
) -> Result<Value, ErrorKind> {
    run_blocking_noted(state, admission, deadline, body, caller, params)
        .await
        .0
}

/// `run_blocking`, plus the backend time-out the body left on its thread
/// (#11215); `None` when the body noted none or never ran to its end.
/// Test: `server_keychain_timeout_reply_and_audit_name_the_wait_then_the_refusal`.
pub(crate) async fn run_blocking_noted(
    state: Arc<State>,
    admission: Arc<Semaphore>,
    deadline: Instant,
    body: MethodFn,
    caller: Caller,
    params: Value,
) -> (Result<Value, ErrorKind>, Option<TimeoutNote>) {
    let until = tokio::time::Instant::from_std(deadline);
    // #9572: the wait for a permit counts against the request's deadline.
    let permit = match tokio::time::timeout_at(until, admission.acquire_owned()).await {
        Ok(Ok(permit)) => permit,
        Ok(Err(_closed)) => return (Err(ErrorKind::Internal), None),
        Err(_elapsed) => return (Err(ErrorKind::DeadlineExceeded), None),
    };
    // #9572: `timeout_at` polls the acquire before its timer, so a free
    // permit is granted past the deadline; the body must not start then.
    // Returning drops the permit, which releases it.
    if Instant::now() >= deadline {
        return (Err(ErrorKind::DeadlineExceeded), None);
    }
    let task = tokio::task::spawn_blocking(move || {
        // #9572: the permit is the thread's, released only when it finishes.
        let _permit = permit;
        // #9572: the body's CLI calls also watch the server's cancel flag.
        let cancel = Arc::clone(&state.cancel);
        // #11215: the pool thread is reused, so the note starts empty.
        crate::store::timeout_note::scoped(|| {
            crate::store::deadline::within(deadline, || {
                crate::store::deadline::cancellable(cancel, || body(&state, caller, params))
            })
        })
    });
    // See #9572: past the deadline and its grace the request answers
    // `DeadlineExceeded`, but the body's thread cannot be cancelled. It keeps
    // running, and keeps its permit, until the backend call returns; the cap
    // bounds such threads.
    match tokio::time::timeout_at(until + BODY_GRACE, task).await {
        Ok(Ok((result, note))) => (result, note),
        Ok(Err(_panicked)) => (Err(ErrorKind::Internal), None),
        Err(_elapsed) => (Err(ErrorKind::DeadlineExceeded), None),
    }
}

/// Why [`serve`] returned.
///
/// What: an idle exit is the normal end of an on-demand server's life; a
/// shutdown is the caller's future resolving (a signal, or a test).
// #9073: this crate's own enum, so a trusty-common bump never changes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ServeExit {
    /// The shutdown future resolved and in-flight connections drained.
    Shutdown,
    /// No connection arrived for the whole idle window.
    Idle,
}

impl ServeExit {
    fn from_uds(exit: UdsServeExit) -> Self {
        match exit {
            UdsServeExit::Shutdown => Self::Shutdown,
            UdsServeExit::Idle => Self::Idle,
        }
    }
}

/// The socket could not be prepared or bound.
///
/// What: the path and the bind layer's reason. Carries nothing a client sent.
/// The reason is opaque (#9073): its type is trusty-common's and not part of
/// this crate's API; read it through `Display` or `downcast_ref`.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ServeError {
    /// The socket path has no parent directory.
    #[error("socket path {path} has no parent directory")]
    NoParent {
        /// The socket path.
        path: PathBuf,
    },
    /// The 0700 socket directory could not be created or verified.
    #[error("cannot prepare socket directory {path}: {source}")]
    SocketDir {
        /// The directory.
        path: PathBuf,
        /// The bind layer's reason.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The bind was refused — including a live instance already serving.
    #[error("cannot bind {path}: {source}")]
    Bind {
        /// The socket path.
        path: PathBuf,
        /// The bind layer's reason, including a live owner already serving.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}

/// Bind the socket and serve until idle or `shutdown`, then unlink it.
///
/// Why: see the module docs.
/// What: first, on a `cli-backends` build, sweeps template files a crashed
/// server left under [`ServerSettings::template_root`] (#7519). An entry the
/// sweep cannot remove does not stop it: every other stale directory is
/// still removed, and the first failure is reported on stderr. A refused
/// root (symlink, too wide, another user's) stops the sweep before any
/// entry. Either way serving goes on; the failed entry stays on disk until
/// a later start removes it, and a refused root also refuses every template
/// write. Then `prepare_socket_dir` on
/// the socket's parent, then
/// `bind_singleton_hardened`, which takes over only a socket the kernel
/// proves nobody serves and refuses a live one, so a second instance never
/// clobbers the first. Serves with an [`IdleTracker`] of
/// [`ServerSettings::idle_timeout`]; #9070: an idle window that ends while
/// an exec grant is live is followed by another ([`serving_ends`]).
/// On return, removes the socket file
/// before the listener drops (the order trusty-common's `RpcServer` uses).
///
/// # Errors
///
/// [`ServeError`] when the directory or the bind is refused; nothing is
/// unlinked in that case.
///
/// Test: `server_exits_when_idle_and_removes_its_socket`,
/// `server_second_instance_is_refused_and_the_first_keeps_serving`,
/// `server_bind_failure_is_reported_and_the_occupant_kept`,
/// `server_startup_sweeps_stale_template_dirs`.
pub async fn serve(
    settings: ServerSettings,
    backends: BackendFactory,
    shutdown: impl Future<Output = ()> + Send,
) -> Result<ServeExit, ServeError> {
    serve_with(settings, backends, StartEnv::default(), shutdown).await
}

/// [`serve`], reporting `start` in `secrets.doctor` (#7519 P4).
///
/// What: the binary's entry point; `start` is what it read from its own
/// environment before the runtime started.
/// Test: `binary_doctor_reports_token_presence_and_never_the_token`.
pub async fn serve_with(
    settings: ServerSettings,
    backends: BackendFactory,
    start: StartEnv,
    shutdown: impl Future<Output = ()> + Send,
) -> Result<ServeExit, ServeError> {
    // #9793: the sandbox comes from `start`, never from the process env.
    let account_home = platform::account_home_dir().ok();
    let state = State::with_start(settings, backends, start, account_home.as_deref());
    serve_state(state, shutdown).await
}

/// Raises a server's cancel flag when dropped (#9572).
///
/// Why: a CLI call in flight when the server exits runs on a blocking thread
/// that [`run_to_exit`] abandons; its process group then outlived the process.
/// What: held by [`serve_state`], so the flag goes up on every way that
/// future ends: an idle exit, a signal and its drain, an error, or the future
/// being dropped (a panic unwinding through `block_on`, or the runtime
/// dropping a spawned serve task). The runner then kills and reaps its group.
/// Test: `server_exit_kills_the_process_group_of_an_in_flight_cli_call`,
/// `server_panic_exit_kills_the_process_group_of_an_in_flight_cli_call`,
/// `sigterm_during_a_cli_call_kills_its_process_group`.
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// [`serve`] over a prepared [`State`].
// #7524: tests set `State::keychain_compiled` to act as either build.
pub(crate) async fn serve_state(
    state: State,
    shutdown: impl Future<Output = ()> + Send,
) -> Result<ServeExit, ServeError> {
    // #9572: lives as long as this future, however it ends.
    let _cancel = CancelOnDrop(Arc::clone(&state.cancel));
    // #7519: owner ruling — a crash skips the template guard's drop, so the
    // leftover is removed here, before any request can write a new one.
    #[cfg(all(unix, feature = "cli-backends"))]
    sweep_templates(&state.settings.template_root);
    let socket = state.settings.socket.clone();
    let dir = socket.parent().ok_or_else(|| ServeError::NoParent {
        path: socket.clone(),
    })?;
    prepare_socket_dir(dir).map_err(|source| ServeError::SocketDir {
        path: dir.to_path_buf(),
        source: Box::new(source),
    })?;
    let listener = bind_singleton_hardened(&socket)
        .await
        .map_err(|source| ServeError::Bind {
            path: socket.clone(),
            source: Box::new(source),
        })?;
    let idle_timeout = state.settings.idle_timeout;
    let state = Arc::new(state);
    let router = Arc::new(build_router(Arc::clone(&state)));
    let mut shutdown = std::pin::pin!(shutdown);
    let exit = loop {
        let exit = serve_until_idle(
            &listener,
            Arc::clone(&router),
            RpcServeOptions::default(),
            shutdown.as_mut(),
            Some(IdleTracker::new(idle_timeout)),
        )
        .await;
        // #9070: an idle window that ends with a live grant starts another;
        // the listener stays bound throughout.
        // #10524: a live unlock grant defers the idle exit too.
        // #12479: and so does a migrate still waiting on a Keychain prompt.
        let unlocked = || {
            matches!(exit, UdsServeExit::Idle)
                && (unlock::grant_keeps_serving(&state) || super::migrate::keeps_serving(&state))
        };
        if serving_ends(exit, &state.grants) && !unlocked() {
            break exit;
        }
    };
    // #10524: the session is over; a live unlock grant ends as `logout`.
    unlock::end_session(&state);
    remove_socket(&socket);
    drop(listener);
    Ok(ServeExit::from_uds(exit))
}

/// Whether [`serve_state`] stops after one serve window ended with `exit`.
///
/// Why: grants live in memory only (Architect ruling 2026-10-10), so an idle
/// exit would end every live grant early and a long-running granted child
/// would lose `secrets.resolve`. Ruling 31's 60 s idle exit is deferred
/// while a grant is unexpired, not removed (#9070).
/// What: a shutdown always stops. An idle exit stops unless
/// [`GrantRegistry::has_unexpired`] is `true`; then [`serve_state`] serves
/// another window, so the exit comes at most one window after the last grant
/// expires or is revoked. A registry error stops: the server exits and every
/// grant goes with it, the fail-closed state.
/// Test: `idle_exit_deferred_while_grant_live`.
pub(crate) fn serving_ends(exit: UdsServeExit, grants: &GrantRegistry) -> bool {
    match exit {
        UdsServeExit::Shutdown => true,
        UdsServeExit::Idle => !grants.has_unexpired().unwrap_or(false),
    }
}

/// How long the process waits at exit for blocking threads still running.
///
/// Why: #9572 — dropping the runtime waits with no limit for every blocking
/// thread, so a call that never returns kept an idled-out server alive.
pub const EXIT_GRACE: Duration = Duration::from_secs(2);

/// Run `future` on `runtime` to completion, then shut the runtime down
/// within [`EXIT_GRACE`].
///
/// Why: #9572 — after a stuck request answers, the server idles out; a
/// plain runtime drop then hung on the stuck thread, and the next client
/// started another server, so one hung process accrued per idle cycle.
/// What: `block_on`, then `shutdown_timeout(EXIT_GRACE)`. A blocking call
/// that is finishing normally gets up to [`EXIT_GRACE`] to end; one that is
/// still running then is abandoned, and the process exits with `future`'s
/// result. A write that call started may or may not land.
/// `shutdown_timeout` rather than `shutdown_background`: the short wait lets
/// a call that is about to finish complete instead of being cut off.
/// If `future` panics, the same bounded shutdown runs and the panic then
/// resumes in the caller.
/// #9572: a CLI call is not abandoned with its process group alive. When
/// `future` awaits [`serve`] inline, as the binary does, the serve future
/// ends or unwinds inside `block_on`, so [`CancelOnDrop`] raises the flag
/// before the grace starts. A serve task spawned on `runtime` is dropped by
/// its workers during the grace. Either way the runner kills its group
/// within one poll.
/// Test: `server_process_exit_is_bounded_while_a_call_is_stuck`,
/// `server_process_exit_is_bounded_when_the_served_future_panics`,
/// `server_exit_kills_the_process_group_of_an_in_flight_cli_call`,
/// `server_panic_exit_kills_the_process_group_of_an_in_flight_cli_call`.
pub fn run_to_exit<T>(runtime: tokio::runtime::Runtime, future: impl Future<Output = T>) -> T {
    // #9572: a panic unwinding out of `block_on` dropped the runtime, which
    // waits with no limit for a stuck thread; catch it, shut down, re-raise.
    let result =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runtime.block_on(future)));
    // See #9572: no stuck thread can hold the process past this bound.
    runtime.shutdown_timeout(EXIT_GRACE);
    match result {
        Ok(value) => value,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

/// Remove stale template directories under `root`, reporting on stderr.
///
/// What: [`crate::store::cli::sweep_stale_templates`]; the report names the
/// directory and a count, or the first error, which names a path, never
/// content. The sweep has already visited every other entry by then.
#[cfg(all(unix, feature = "cli-backends"))]
fn sweep_templates(root: &Path) {
    match crate::store::cli::sweep_stale_templates(root) {
        Ok(0) => {}
        Ok(removed) => eprintln!(
            "trusty-secrets: removed {removed} stale template director{} under {}",
            if removed == 1 { "y" } else { "ies" },
            root.display()
        ),
        Err(e) => eprintln!("trusty-secrets: template sweep incomplete: {e}"),
    }
}

/// Unlink the socket file; already gone is fine.
fn remove_socket(socket: &Path) {
    if let Err(e) = std::fs::remove_file(socket)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("trusty-secrets: could not remove {}: {e}", socket.display());
    }
}
