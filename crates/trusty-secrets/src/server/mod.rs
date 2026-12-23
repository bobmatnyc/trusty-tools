//! The `server` feature: `secrets.*` on an on-demand Unix socket (S2, #9065).
//!
//! Why: owner ruling 24 — trusty-secrets serves its own socket; the tm daemon
//! and the console are clients. Ruling 28 — the socket spawns on first call
//! and exits when idle, so nothing is resident at rest and there is no launchd
//! job. Ruling 31 fixes the path (`~/.trusty-tools/trusty-secrets/secrets.sock`,
//! parent 0700) and the 60 s idle exit. Ruling 32 — the UDS stack is
//! trusty-common's.
//! What, in request order:
//! - [`settings`] — socket, index and config paths, and the idle window.
//! - `router` — bind, uid-checked serve loop, unlink on exit.
//! - [`project`] — a request's project directory to scopes and a backend.
//! - `methods` and `doctor` — the six S2 method bodies. None returns a
//!   secret value.
//! - `exec` — `secrets.grant`, `secrets.resolve` and `secrets.revoke`
//!   (S8 slice 2, #9070). `secrets.resolve` is the one method that returns
//!   a value, and only to a caller inside a live exec grant.
//! - [`audit`] and `gate` — the credential access audit trail (#4567):
//!   one record per `set`/`delete` call, per `copy` key, per denied `list`,
//!   per granted key, per `resolve` and per `revoke`, each naming the
//!   caller's pid.
//! - [`errors`] — the fixed error text every failure is reported with.
//! - [`client`] — the minimal spawn-on-first-call helper.
//! - [`grant`] and [`ancestry`] — the in-memory exec-grant registry and the
//!   process-ancestry checks `secrets.grant` and `secrets.resolve` use (S8,
//!   #9070).
//! - `sandbox` — under `TRUSTY_SANDBOX=1`, `file` consent from the sandbox
//!   home's machine config, and no Keychain or CLI backend (#9793).
//! - `bridge` — `secrets.bridge.*`, the console bridge's entries: the
//!   console's verdict on its HTTP client, taken only from the verified
//!   `trusty-console` peer (S3a, #9066).
//!
//! `router` and `methods` are private (#9073): S8 changes the method table
//! and the body signature, so only the re-exports below are public.
//!
//! No item here logs or formats a request, a response, or a value.
//! Test: `server_tests.rs` beside this module (real sockets in temp dirs,
//! `MemoryBackend`), and `tests/on_demand_server.rs` (the real binary).
//!
//! Governing document: DOC-74 §15.2, §15.6
//! (`docs/specs/DOC-74-secrets-integration.md`).

// #9070: S8 slice 3, the flag-set method body.
mod agents_flag;
// #9070: S8 — exec grants; #9066: the walk moved to the `ancestry` feature,
// re-exported here so every `server::ancestry` path holds.
pub use crate::ancestry;
// #10459 P1: the Architect launch-record check for `set` and a local `copy`.
mod architect;
pub mod audit;
// #9066: S3a, the console bridge's verdict.
mod bridge;
pub mod client;
// #10998: `copy` from a named source (a Keychain item or another vault).
mod copy_source;
// #7520 S2: RLIMIT_CORE=0 at start (ruling Dd8).
mod core_dump;
// #7524 P2-M1: one table for the server's deadline and the client's wait.
mod deadline;
mod doctor;
// #14103: `secrets.set`'s 1Password mirror.
mod dual_write;
pub mod errors;
// #9070: S8 slice 2, the exec-grant method bodies.
mod exec;
mod gate;
pub mod grant;
// #10524: `secrets.migrate`, the vault blob migration.
mod migrate;
// #11215: the timestamp on the server's start and exit lines.
#[cfg(test)]
mod grant_fakes;
mod log_stamp;
mod methods;
pub mod project;
// #10524: the unlock grant's power watcher and its two methods.
mod power;
// #11464: the remote gate's server methods and its forced-command front.
mod remote;
mod remote_gate;
mod router;
// #9793: the sandbox consent override and backend refusal.
mod sandbox;
pub mod settings;
// #10386: a server that judges every caller a person, for consumer tests.
#[cfg(any(test, feature = "test-support"))]
mod test_support;
// #9069: `copy` to a write-only sync target.
mod sync_target;
// #10459 PR1: main-thread tickets for the Architect (DOC-86 §2).
mod ticket;
mod ticket_checks;
mod ticket_methods;
mod tools;
mod unlock;
// #14103: `secrets.vault_preview` and `secrets.vault_apply` (design §2.9).
mod vault_org;

pub use ancestry::{
    OsProcessTable, ProcComm, ProcessError, ProcessTable, StartTime, has_agent_ancestor,
    is_self_or_descendant,
};
pub use architect::ArchitectRefusal;
pub use audit::{
    AUDIT_STREAM, AuditDecision, AuditMethod, AuditReason, AuditRecord, AuditSource, AuditStream,
    BackendWait, MigrationAudit, RemoteAgent, ServedFrom,
};
// #10524: why an unlock grant ended, as its audit records name it.
pub use crate::store::grant_cache::DropReason as GrantDropReason;
pub use client::{ClientError, OnDemandSecrets, RpcFailure, SECRETS_EXTERNAL_ENV, SECRETS_SERVICE};
pub use copy_source::CopySourceAudit;
pub use core_dump::disable_core_dumps;
pub use doctor::{
    BackendStatus, DOCTOR, DoctorResponse, HeadlessReadiness, StoragePosture, Unavailable,
};
pub use errors::ErrorKind;
pub use grant::{
    Clock, ClockError, DEFAULT_MAX_TTL, GrantError, GrantRegistry, GrantRequest, GrantScope,
    GrantToken, MAX_LIVE_GRANTS, MintedGrant, SystemClock,
};
pub use log_stamp::log_stamp;
pub use methods::PROJECT_FIELD;
pub use project::{PROJECT_CONFIG_SUBPATH, ProjectContext};
pub use remote_gate::{
    EXIT_REFUSED, EXIT_UNAVAILABLE, EXIT_USAGE, FRAME_READ_TIMEOUT, GATE_DEADLINE, GATE_SUBCOMMAND,
    GateConfig, GateReply, MAX_FRAME_BYTES, SERVER_ABSENT, gate_reply,
    run_from_args as run_remote_gate_from_args, run_remote_gate,
};
pub use router::{
    BackendFactory, EXIT_GRACE, ServeError, ServeExit, StartEnv, State, backends_for,
    default_backends, run_to_exit, serve, serve_with,
};
// #10386: consumer tests store keys through a real server whatever the host.
pub use sandbox::SandboxEnv;
pub use settings::{
    AUDIT_LOG_SUBPATH, CACHE_MAX_AGE_ENV, DEFAULT_AUDIT_MAX_BYTES, DEFAULT_CACHE_MAX_AGE,
    DEFAULT_IDLE_TIMEOUT, DEFAULT_UNLOCK_TTL, IDLE_TIMEOUT_ENV, INDEX_DIR_ENV, SOCKET_ENV,
    SOCKET_SUBPATH, ServerSettings, SettingsError, UNLOCK_TTL_ENV, template_root_beside,
};
#[cfg(any(test, feature = "test-support"))]
pub use test_support::{serve_with_agent_callers, serve_without_agent_callers};
pub use ticket::{
    TICKET_TTL, TicketAudit, TicketEvent, TicketKind, TicketOp, TicketRefusal, TicketStore,
    VoidCause,
};
pub use tools::DetectedTool;

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
