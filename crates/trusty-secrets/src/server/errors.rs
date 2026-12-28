//! Fixed error text for every `secrets.*` failure (DOC-74 §15.6, S3a row 1).
//!
//! Why: the UDS router's own decode error is `params do not decode: {e}`, and
//! a serde message can quote the field it rejected — for `secrets.set`, the
//! value. Every failure this server reports is therefore one of a closed set
//! of kinds, and the wire text is built from the method name and the kind
//! alone. No request field, path, or library message ever reaches it.
//! What: [`ErrorKind`] (one variant per failure class), its mapping from
//! [`SecretsError`], and the crate-private `ErrorKind::to_rpc`, which renders
//! `"<method>: <fixed text>"` plus `data: {"kind": "<kind>"}`.
//! Test: `server_error_text_is_fixed_per_method_and_kind`,
//! `server_malformed_set_never_echoes_its_value`,
//! `server_resolver_errors_have_their_own_wire_kinds`.

use trusty_common::uds::server::{CODE_INTERNAL_ERROR, CODE_INVALID_PARAMS, RpcError};

use crate::api::SecretsError;
use crate::store::timeout_note::TimeoutNote;

/// Every failure a `secrets.*` method reports.
///
/// Why: see the module docs. A variant carries no data, so nothing a caller
/// sent can travel back in it.
/// What: `Copy`; [`ErrorKind::as_str`] is the machine-readable kind,
/// [`ErrorKind::text`] the human sentence, [`ErrorKind::code`] the JSON-RPC
/// code. `#[non_exhaustive]` binds other crates only: the matches in this
/// file stay exhaustive, so a new kind fails the build until it has a kind
/// string, a sentence and a code. A new kind must also join
/// `ErrorKind::ALL`, or the client reads it from the wire as `None`.
/// Every variant carries an explicit discriminant, and those values are a
/// public contract: a new kind takes the next unused value after the last
/// one, never a slot before it (see #7524 and the trusty-secrets 0.1.2
/// accepted-break declaration).
/// Test: `server_error_text_is_fixed_per_method_and_kind`,
/// `error_kind_all_lists_every_variant_once`,
/// `error_kind_discriminants_are_pinned`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The params are not an object of the method's shape.
    InvalidParams = 0,
    /// The `project` path is not an absolute path to a directory.
    ProjectInvalid = 1,
    /// No project or owner scope could be derived for the project.
    ProjectUnresolved = 2,
    /// The request named a vault outside the project's scopes.
    VaultOutOfScope = 3,
    /// The value was refused before it reached a backend.
    InvalidValue = 4,
    /// The key is not in the vault.
    NotFound = 5,
    /// The backend cannot perform the operation.
    Unsupported = 6,
    /// The configured backend is not in this build.
    UnknownBackend = 7,
    /// The backend failed.
    BackendFailed = 8,
    /// The backend took a new key, the index write failed, and the cleanup
    /// delete failed too: the backend may hold an entry no index row lists.
    // #9065: distinct from `BackendFailed` so a caller knows to reconcile.
    OrphanedBackendEntry = 9,
    /// The names-only index does not parse. Never reset.
    IndexCorrupt = 10,
    /// The index lock stayed held past its wait bound.
    IndexBusy = 11,
    /// A secrets file could not be read or written.
    StorageUnavailable = 12,
    /// A `secrets:` config section does not parse.
    ConfigInvalid = 13,
    /// `$HOME` is unknown.
    HomeUnavailable = 14,
    /// `copy` named the same backend twice.
    SameBackend = 15,
    /// An agent-parent process called an operator-only method (#10386).
    // #7525: its own kind so a refusal never reads as a miss or a failure.
    // #10459: a denied key is `AgentKeyDenied` now.
    AgentUseRefused = 16,
    /// An env-map entry broke a rule before any resolution started.
    InvalidEnvEntry = 17,
    /// A `secret://` reference in an env map did not resolve.
    EnvResolutionFailed = 18,
    /// A `.env` line is outside the supported subset.
    DotenvSyntax = 19,
    /// The project's `origin` remote is not on github.com.
    // #9328: owner ruling 06 R3, its own kind so it never reads as a guess.
    RemoteHostUnsupported = 20,
    /// A value file or directory failed its mode, owner or symlink check.
    // #9326: its own kind so a refusal never reads as an I/O failure.
    StorageRefused = 21,
    /// The tracked project config selected `file` on a Keychain build.
    // #9326: Architect ruling, basis ruling 06 R2.
    TrackedBackendRefused = 22,
    /// The credential access audit record could not be guaranteed.
    // #4567: fail-closed on an allowed set, delete or copy (DOC-45 C-7.12).
    AuditUnavailable = 23,
    /// The tracked project config tried to turn the audit off.
    // #4567: DOC-45 C-7.10 — only the untracked machine config may.
    TrackedAuditRefused = 24,
    /// The tracked project config set a CLI `account` or `config_path`.
    // #7519: owner ruling 2026-10-07 — only the machine config may.
    TrackedCliSettingRefused = 25,
    /// A CLI-backed backend's program is not installed.
    // #7519: A4 — fails closed with its own kind, never a generic failure.
    CliNotInstalled = 26,
    /// A CLI-backed backend is locked or signed out; never a miss.
    // #7519: A3/A4.
    BackendLocked = 27,
    /// A value write into `file` on a Keychain build without the machine
    /// config's selection.
    // #7524 H1: owner ruling item 74.
    FileBackendNotSelected = 28,
    /// A server-side fault, e.g. a handler task that did not finish.
    Internal = 29,
    /// A CLI-backed backend the machine config has not enabled.
    // #7519: P1 carry-over (a); refused before any process is spawned.
    BackendNotEnabled = 30,
    /// The request ran past the server's deadline for its method.
    // #7524 P2-M1: its own kind, so a caller knows a write may have landed.
    DeadlineExceeded = 31,
    /// A delete found no 1Password vault visible to this identity.
    // #7524 P2-M3 fix round: its own kind, so the wire text names the escapes.
    VaultNotVisible = 32,
    /// A backend call ran past its time limit, e.g. an unanswered Keychain
    /// access prompt.
    // #7524 P2-L7: its own kind, so a caller knows a write may still land.
    BackendTimeout = 33,
    /// No exec grant allows the call: an unknown, expired or revoked token,
    /// a key outside the grant, or a caller outside the granted tree.
    // #9070: ONE kind for every grant refusal, so a refusal says nothing
    // about which check failed (DOC-74 §15.8).
    GrantRefused = 34,
    /// The server already holds its most live exec grants.
    // #9070: the next unused value.
    GrantLimitReached = 35,
    /// A console bridge call came from a peer that is not the verified
    /// console.
    // #9066: the next unused value; its own kind, so it never reads as a
    // grant or agent refusal.
    BridgeRefused = 36,
    /// An agent-parent process asked to read or write a key the operator
    /// denied to agents.
    // #10459: split from `AgentUseRefused` (reverses #10386 Q6), so a
    // refusal names which rule applied.
    AgentKeyDenied = 37,
    /// A main-thread ticket was not minted: minting is off, or a mint check
    /// failed.
    // #10459 PR1: the next unused value; ONE kind for every mint refusal,
    // so a refusal names no check (the audit record's `reason_arm` does).
    TicketRefused = 38,
    /// A remote-gate call was refused: the host, project or key is not on
    /// the account's allowlist.
    // #11464: the next unused value; ONE kind, so a refusal names no check.
    RemoteRefused = 39,
    /// A `secrets.gate` call came from a peer that is not the verified gate.
    // #11464 D3a: the next unused value; like `BridgeRefused`, names no check.
    GateRefused = 40,
    /// A Keychain call did not answer in time, most often because a macOS
    /// access prompt is open or the item's ACL pins an older code signature.
    // #11429: the next unused value; a Keychain time-out told apart from
    // `BackendTimeout`, with the outcome-unknown wording and the remedy.
    KeychainAccessPrompt = 41,
    /// The Keychain refused this server: its process has no GUI login
    /// session access, e.g. it was started from an SSH login.
    // #10589: the next unused value; named so `set` says why it failed.
    KeychainNoSession = 42,
    /// A grant or resolve named a site the account's `secrets.header_sites`
    /// does not list for the key; no backend was opened.
    // #14196: the next unused value; the reply names the key and the site.
    SiteNotListed = 43,
}

impl ErrorKind {
    /// Every kind, for the wire-to-kind lookup and the kind-table tests.
    pub(crate) const ALL: [Self; 44] = [
        Self::InvalidParams,
        Self::ProjectInvalid,
        Self::ProjectUnresolved,
        Self::VaultOutOfScope,
        Self::InvalidValue,
        Self::NotFound,
        Self::Unsupported,
        Self::UnknownBackend,
        Self::BackendFailed,
        Self::OrphanedBackendEntry,
        Self::IndexCorrupt,
        Self::IndexBusy,
        Self::StorageUnavailable,
        Self::ConfigInvalid,
        Self::HomeUnavailable,
        Self::SameBackend,
        Self::AgentUseRefused,
        Self::InvalidEnvEntry,
        Self::EnvResolutionFailed,
        Self::DotenvSyntax,
        Self::RemoteHostUnsupported,
        Self::StorageRefused,
        Self::TrackedBackendRefused,
        Self::AuditUnavailable,
        Self::TrackedAuditRefused,
        Self::TrackedCliSettingRefused,
        Self::CliNotInstalled,
        Self::BackendLocked,
        Self::FileBackendNotSelected,
        Self::Internal,
        Self::BackendNotEnabled,
        Self::DeadlineExceeded,
        Self::VaultNotVisible,
        Self::BackendTimeout,
        Self::GrantRefused,
        Self::GrantLimitReached,
        Self::BridgeRefused,
        Self::AgentKeyDenied,
        Self::TicketRefused,
        Self::RemoteRefused,
        Self::GateRefused,
        Self::KeychainAccessPrompt,
        Self::KeychainNoSession,
        Self::SiteNotListed,
    ];

    /// The kind whose [`ErrorKind::as_str`] is `kind`; `None` for a kind this
    /// build does not know, e.g. one a newer server sent.
    /// Test: `client_rpc_failure_reads_every_kind_from_the_wire`.
    pub(crate) fn from_wire(kind: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == kind)
    }

    /// The machine-readable kind, sent as `error.data.kind`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidParams => "invalid_params",
            Self::ProjectInvalid => "project_invalid",
            Self::ProjectUnresolved => "project_unresolved",
            Self::VaultOutOfScope => "vault_out_of_scope",
            Self::InvalidValue => "invalid_value",
            Self::NotFound => "not_found",
            Self::Unsupported => "unsupported",
            Self::UnknownBackend => "unknown_backend",
            Self::BackendFailed => "backend_failed",
            Self::OrphanedBackendEntry => "orphaned_backend_entry",
            Self::IndexCorrupt => "index_corrupt",
            Self::IndexBusy => "index_busy",
            Self::StorageUnavailable => "storage_unavailable",
            Self::ConfigInvalid => "config_invalid",
            Self::HomeUnavailable => "home_unavailable",
            Self::SameBackend => "same_backend",
            Self::AgentUseRefused => "agent_use_refused",
            Self::InvalidEnvEntry => "invalid_env_entry",
            Self::EnvResolutionFailed => "env_resolution_failed",
            Self::DotenvSyntax => "dotenv_syntax",
            Self::RemoteHostUnsupported => "remote_host_unsupported",
            Self::StorageRefused => "storage_refused",
            Self::TrackedBackendRefused => "tracked_backend_refused",
            Self::AuditUnavailable => "audit_unavailable",
            Self::TrackedAuditRefused => "tracked_audit_refused",
            Self::TrackedCliSettingRefused => "tracked_cli_setting_refused",
            Self::CliNotInstalled => "cli_not_installed",
            Self::BackendLocked => "backend_locked",
            Self::FileBackendNotSelected => "file_backend_not_selected",
            Self::BackendNotEnabled => "backend_not_enabled",
            Self::DeadlineExceeded => "deadline_exceeded",
            Self::VaultNotVisible => "vault_not_visible",
            Self::BackendTimeout => "backend_timeout",
            Self::GrantRefused => "grant_refused",
            Self::GrantLimitReached => "grant_limit_reached",
            Self::BridgeRefused => "bridge_refused",
            Self::AgentKeyDenied => "agent_key_denied",
            Self::TicketRefused => "ticket_refused",
            Self::RemoteRefused => "remote_refused",
            Self::GateRefused => "gate_refused",
            Self::KeychainAccessPrompt => "keychain_access_prompt",
            Self::KeychainNoSession => "keychain_no_session",
            Self::SiteNotListed => "site_not_listed",
            Self::Internal => "internal",
        }
    }

    /// The fixed human sentence for this kind.
    pub fn text(self) -> &'static str {
        match self {
            Self::InvalidParams => "the params do not match this method's request shape",
            Self::ProjectInvalid => "`project` must be an absolute path to a directory",
            // #11346: name the remedy — an `origin` remote or the local key.
            Self::ProjectUnresolved => {
                "cannot determine the project's scopes from its git remote or config; \
                 add an `origin` remote or run `git config --local trusty.secrets.repo <owner>/<repo>`"
            }
            Self::VaultOutOfScope => "the vault is not one of this project's scopes",
            Self::InvalidValue => "the secret value was refused",
            Self::NotFound => "the key is not in that vault",
            Self::Unsupported => "the backend does not support this operation",
            Self::UnknownBackend => "the configured backend is not available in this build",
            Self::BackendFailed => "the secrets backend failed",
            Self::OrphanedBackendEntry => {
                "the index write and its cleanup both failed; the backend may hold an entry no index row lists"
            }
            Self::IndexCorrupt => "the secrets index is corrupt; it was left untouched",
            Self::IndexBusy => "the secrets index is busy; retry",
            Self::StorageUnavailable => "a secrets file could not be read or written",
            Self::ConfigInvalid => "a `secrets:` config section is invalid",
            Self::HomeUnavailable => "the home directory is unavailable",
            Self::SameBackend => "the source and destination backends are the same",
            // #10459: a denied key has its own kind, `AgentKeyDenied`.
            Self::AgentUseRefused => {
                "this operation is operator-only; a process under Claude Code may not call it"
            }
            Self::AgentKeyDenied => {
                "the operator denied this key to agents (per-key deny); a process under Claude Code may not read or write it"
            }
            Self::InvalidEnvEntry => "an env-map entry is invalid",
            Self::EnvResolutionFailed => "a `secret://` reference in the env map did not resolve",
            Self::DotenvSyntax => "a `.env` line is outside the supported syntax",
            Self::RemoteHostUnsupported => {
                "the project's `origin` remote is not on github.com; only github.com remotes are supported"
            }
            Self::StorageRefused => {
                "a secrets file or directory failed its permission, owner or symlink check; it was refused"
            }
            Self::TrackedBackendRefused => {
                "the project's tracked config may not select the `file` backend on a build with a Keychain; set `secrets.default_backend: file` in the machine config ~/.trusty-tools/trusty-common/config.yaml instead"
            }
            // #4567: fixed text, no path or value. Usually returned before the
            // backend call; after a completed one the change stands (DOC-45 C-7.7a).
            // #9621: the write-ahead paths fail before any change, so the text
            // no longer says one "may already have been applied".
            Self::AuditUnavailable => {
                "the credential access audit log could not be written; no value was returned, and a requested change was made only if the record failed after the backend call"
            }
            Self::TrackedAuditRefused => {
                "the project's tracked config may not turn the credential audit off; set `secrets.audit: false` in the machine config ~/.trusty-tools/trusty-common/config.yaml instead"
            }
            Self::TrackedCliSettingRefused => {
                "the project's tracked config may not set a backend `account` or `config_path`; set it in the machine config ~/.trusty-tools/trusty-common/config.yaml instead"
            }
            // #7524 P2-M2: names the `program` pin; no backend searches PATH.
            Self::CliNotInstalled => {
                "the secrets backend's command-line tool was not found; set `secrets.<backend>.program` in the machine config ~/.trusty-tools/trusty-common/config.yaml to its absolute path (1Password also looks in fixed system directories, never PATH)"
            }
            // #7519 P3: ruling 6 — the wire text names Keeper's one-time step.
            Self::BackendLocked => {
                "the secrets backend is locked or signed out; unlock or sign in to it and retry (Keeper first needs a person to approve this device and turn on persistent login)"
            }
            Self::FileBackendNotSelected => {
                "this build has a Keychain, so a value is written to the plaintext `file` backend only when the machine config selects it; set `secrets.default_backend: file` in the machine config ~/.trusty-tools/trusty-common/config.yaml to allow it"
            }
            Self::BackendNotEnabled => {
                "the secrets backend is not enabled on this machine; enable it in the machine config ~/.trusty-tools/trusty-common/config.yaml"
            }
            // #7524 P2-M1: a CLI killed mid-write cannot say whether it landed.
            Self::DeadlineExceeded => {
                "the request ran past the server's deadline and was stopped; a backend write already under way may have landed, so check the backend before retrying"
            }
            // #7524 P2-M3 fix round: both ways out of a delete that would
            // otherwise fail on every call.
            Self::VaultNotVisible => {
                "1Password shows no vault with this name to this identity, so the key may still be held there and its index row was kept; create the vault in 1Password, or stop enabling 1Password by removing the `secrets.onepassword` section (and any `secrets.default_backend: onepassword`) from the machine config ~/.trusty-tools/trusty-common/config.yaml"
            }
            // #7524 P2-L7: the abandoned call may still complete.
            Self::BackendTimeout => {
                "the secrets backend did not answer in time, for example while a Keychain access prompt waits; the call was abandoned, not stopped, so a write may still land, and that key refuses further calls until the abandoned call ends; check the backend before retrying"
            }
            // #9070: one sentence for every refusal; it names no check.
            Self::GrantRefused => {
                "no exec grant allows this call: the token is unknown, expired or revoked, the key is outside the grant, or the calling process is outside the granted process tree"
            }
            Self::GrantLimitReached => {
                "the server holds the most live exec grants it allows; revoke one or wait for one to expire"
            }
            // #9066: names no check, as `GrantRefused` names none.
            Self::BridgeRefused => {
                "a console bridge call is accepted only from the verified trusty-console process, running outside any Claude Code process tree; this caller was not verified"
            }
            // #10459 PR1: names no check, as `GrantRefused` names none.
            Self::TicketRefused => {
                "no main-thread ticket was minted: minting is off, or the caller is not the Architect's registered hook"
            }
            // #11464: names no check, as `TicketRefused` names none.
            Self::RemoteRefused => {
                "a remote-gate call was refused: the host, project or key is not allowed"
            }
            // #11464 D3a: names no check, as `BridgeRefused` names none.
            Self::GateRefused => {
                "a gate call is accepted only from the verified remote gate, running below sshd and outside any Claude Code process tree; this caller was not verified"
            }
            // #11429: outcome unknown, never "not stored"; names no key.
            Self::KeychainAccessPrompt => {
                "the Keychain did not answer in time, usually because a macOS access prompt is open or the item's access list names an older trusty-secrets binary; outcome unknown: the call was abandoned, not stopped, so a write may still land once the prompt is approved; answer the prompt (Always Allow), then verify with `tm secrets list` before writing again"
            }
            // #10589: names the cause and both ways out.
            Self::KeychainNoSession => {
                "the Keychain refused this trusty-secrets server: it was started outside a macOS GUI login session (for example from SSH), so it has no access to the login Keychain; unlock it for this session with `security unlock-keychain ~/Library/Keychains/login.keychain-db`, then end the server with `pkill -x trusty-secrets` and retry, or run the command from a terminal in the GUI login session"
            }
            // #14196: the reply's own text names the key and the site.
            Self::SiteNotListed => {
                "the site is not listed for that key in secrets.header_sites of this account's machine config; the key was not read"
            }
            Self::Internal => "internal error",
        }
    }

    /// The JSON-RPC error code: `-32602` for bad params, `-32603` for
    /// [`ErrorKind::Internal`], and `-32050` minus the kind's index otherwise.
    /// A new kind takes the next unused code, so no code changes meaning.
    pub fn code(self) -> i64 {
        match self {
            Self::InvalidParams => CODE_INVALID_PARAMS,
            Self::Internal => CODE_INTERNAL_ERROR,
            Self::ProjectInvalid => -32050,
            Self::ProjectUnresolved => -32051,
            Self::VaultOutOfScope => -32052,
            Self::InvalidValue => -32053,
            Self::NotFound => -32054,
            Self::Unsupported => -32055,
            Self::UnknownBackend => -32056,
            Self::BackendFailed => -32057,
            Self::IndexCorrupt => -32058,
            Self::IndexBusy => -32059,
            Self::StorageUnavailable => -32060,
            Self::ConfigInvalid => -32061,
            Self::HomeUnavailable => -32062,
            Self::SameBackend => -32063,
            Self::OrphanedBackendEntry => -32064,
            Self::AgentUseRefused => -32065,
            Self::InvalidEnvEntry => -32066,
            Self::EnvResolutionFailed => -32067,
            Self::DotenvSyntax => -32068,
            Self::RemoteHostUnsupported => -32069,
            // #9326: the next unused code.
            Self::StorageRefused => -32070,
            Self::TrackedBackendRefused => -32071,
            // #4567: the next unused codes.
            Self::AuditUnavailable => -32072,
            Self::TrackedAuditRefused => -32073,
            // #7519: the next unused codes.
            Self::TrackedCliSettingRefused => -32074,
            Self::CliNotInstalled => -32075,
            Self::BackendLocked => -32076,
            // #7524: the next unused code.
            Self::FileBackendNotSelected => -32077,
            // #7519: the next unused code after #7524's.
            Self::BackendNotEnabled => -32078,
            // #7524 P2-M1: the next unused code.
            Self::DeadlineExceeded => -32079,
            // #7524 P2-M3 fix round: the next unused code.
            Self::VaultNotVisible => -32080,
            // #7524 P2-L7: the next unused code.
            Self::BackendTimeout => -32081,
            // #9070: the next unused codes.
            Self::GrantRefused => -32082,
            Self::GrantLimitReached => -32083,
            // #9066: the next unused code.
            Self::BridgeRefused => -32084,
            // #10459: the next unused code.
            Self::AgentKeyDenied => -32085,
            // #10459 PR1: the next unused code.
            Self::TicketRefused => -32086,
            // #11464: the next unused code.
            Self::RemoteRefused => -32087,
            // #11464 D3a: the next unused code.
            Self::GateRefused => -32088,
            // #11429: the next unused code.
            Self::KeychainAccessPrompt => -32089,
            // #10589: the next unused code.
            Self::KeychainNoSession => -32090,
            // #14196: the next unused code.
            Self::SiteNotListed => -32091,
        }
    }

    /// The wire error for this kind on `method`.
    ///
    /// What: message `"<method>: <text>"`, code [`ErrorKind::code`], data
    /// `{"kind": <as_str>}`. `method` is always one of this server's own
    /// `&'static` method names, never the caller's string.
    /// Test: `server_error_text_is_fixed_per_method_and_kind`.
    // #9073: crate-private; `RpcError` is trusty-common's type.
    pub(crate) fn to_rpc(self, method: &'static str) -> RpcError {
        RpcError::new(self.code(), format!("{method}: {}", self.text()))
            .with_data(serde_json::json!({ "kind": self.as_str() }))
    }

    /// [`ErrorKind::to_rpc`], with a [`ErrorKind::BackendTimeout`] told
    /// apart by the request's time-out `note` (#11215).
    ///
    /// Why: a bare "did not answer in time" left the caller unable to tell a
    /// call that waited out its limit from one refused at once because an
    /// earlier call on the item still hangs, and named no way out.
    /// What: for `BackendTimeout` with a note, the message names the backend,
    /// either the seconds this call waited or the at-once refusal, and the
    /// recovery step; `data` adds `waited_ms` and `abandoned_item`. #12590:
    /// a note carrying a migrate `stop` is that text for any kind (#14196: so
    /// is a site refusal's, which names the key and the site). Else the text
    /// is built from the backend id, a duration and a flag alone, never a
    /// vault, key or value. Every other case is [`ErrorKind::to_rpc`].
    /// Test: `server_keychain_timeout_reply_and_audit_name_the_wait_then_the_refusal`,
    /// `timeout_reply_text_names_wait_or_refusal_and_the_recovery`.
    pub(crate) fn to_rpc_noted(self, method: &'static str, note: Option<&TimeoutNote>) -> RpcError {
        // #12590: a stopped migrate step's reply names the step, any kind.
        if let Some(stop) = note.and_then(|note| note.stop.as_deref()) {
            return RpcError::new(self.code(), format!("{method}: {stop}"))
                .with_data(serde_json::json!({ "kind": self.as_str() }));
        }
        let Some(note) =
            note.filter(|_| matches!(self, Self::BackendTimeout | Self::KeychainAccessPrompt))
        else {
            return self.to_rpc(method);
        };
        RpcError::new(self.code(), format!("{method}: {}", timeout_text(note))).with_data(
            serde_json::json!({
                "kind": self.as_str(),
                "waited_ms": u64::try_from(note.waited.as_millis()).unwrap_or(u64::MAX),
                "abandoned_item": note.abandoned_item,
            }),
        )
    }
}

/// The step that clears a hung item: the abandoned set lives in the server
/// process, so a new process starts with none (#11215).
const TIMEOUT_RECOVERY: &str = "answer or dismiss any open macOS Keychain access prompt, or end \
     the server with `pkill -x trusty-secrets` (the next call starts a fresh one), then retry; \
     outcome unknown: a write the abandoned call carried may still land, so verify with `tm \
     secrets list` before writing it again";

/// The sentence for one noted time-out; see [`ErrorKind::to_rpc_noted`].
///
/// What: #11786 — a Keychain time-out that waited names the item's service
/// (and the vault blob that may hold it) and says a Keychain authorization
/// prompt on this Mac's console is the likely cause, to be answered there.
/// Test: `timeout_reply_text_names_wait_or_refusal_and_the_recovery`,
/// `list_timeout_reply_names_the_hung_keychain_item_and_the_prompt`.
pub(crate) fn timeout_text(note: &TimeoutNote) -> String {
    let keychain = note.backend == crate::api::BackendId::KEYCHAIN;
    let backend = if keychain {
        "the Keychain".to_owned()
    } else {
        format!("the {} backend", note.backend)
    };
    // #11786: name the item and the prompt the caller has to answer.
    let cause = if keychain {
        prompt_cause(note)
    } else {
        String::new()
    };
    if note.abandoned_item {
        format!(
            "refused at once: an earlier call to {backend} on this item did not answer in time \
             and is still waiting, and the item refuses calls until it ends; \
             {cause}{TIMEOUT_RECOVERY}"
        )
    } else if note.waited.is_zero() {
        format!(
            "{backend} was not called: earlier backend calls used the whole request deadline; \
             retry, and if it repeats, {TIMEOUT_RECOVERY}"
        )
    } else {
        format!(
            "{backend} did not answer in time: this call waited {:.1} s and was abandoned, and \
             the item refuses calls until it ends; {cause}{TIMEOUT_RECOVERY}",
            note.waited.as_secs_f64()
        )
    }
}

/// The likely cause of a Keychain time-out and where to answer it (#11786).
///
/// What: names the item's service when the note carries one, and the vault
/// blob when the item may live inside it. Built from fixed Keychain service
/// names or the vault the caller named, never a key or value.
fn prompt_cause(note: &TimeoutNote) -> String {
    let item = match (&note.service, note.in_blob) {
        (Some(service), true) => format!(
            " for the Keychain item `{service}` (or the vault blob `{}` that holds it after \
             `tm secrets migrate`)",
            crate::store::vault_blob::BLOB_SERVICE
        ),
        (Some(service), false) => format!(" for the Keychain item `{service}`"),
        (None, _) => String::new(),
    };
    format!(
        "the likely cause is a Keychain authorization prompt{item} waiting on this Mac's \
         console: answer it there (Always Allow); otherwise "
    )
}

impl From<SecretsError> for ErrorKind {
    /// Fold a store error into its kind, dropping every field it carried.
    fn from(error: SecretsError) -> Self {
        match error {
            SecretsError::InvalidKey { .. }
            | SecretsError::InvalidName { .. }
            | SecretsError::InvalidReference { .. } => Self::InvalidParams,
            SecretsError::InvalidValue { .. } => Self::InvalidValue,
            SecretsError::NotFound { .. } => Self::NotFound,
            SecretsError::Backend { .. } => Self::BackendFailed,
            SecretsError::OrphanedBackendEntry { .. } => Self::OrphanedBackendEntry,
            SecretsError::Unsupported { .. } => Self::Unsupported,
            SecretsError::UnknownBackend { .. } => Self::UnknownBackend,
            SecretsError::IndexCorrupt { .. } => Self::IndexCorrupt,
            SecretsError::Io { .. } => Self::StorageUnavailable,
            SecretsError::LockTimeout { .. } => Self::IndexBusy,
            SecretsError::Config { .. } => Self::ConfigInvalid,
            SecretsError::ScopeUndetermined { .. } => Self::ProjectUnresolved,
            // #9328: ruling 06 — out-of-scope vaults and non-github.com remotes.
            SecretsError::VaultOutOfScope { .. } => Self::VaultOutOfScope,
            SecretsError::UnsupportedRemoteHost { .. } => Self::RemoteHostUnsupported,
            // #9326: the file backend's mode, owner or symlink refusal.
            SecretsError::StorageRefused { .. } => Self::StorageRefused,
            SecretsError::TrackedBackendRefused { .. } => Self::TrackedBackendRefused,
            // #7519: the tracked CLI-setting refusal and the CLI backends' failures.
            SecretsError::TrackedCliSettingRefused { .. } => Self::TrackedCliSettingRefused,
            SecretsError::CliNotInstalled { .. } => Self::CliNotInstalled,
            SecretsError::BackendLocked { .. } => Self::BackendLocked,
            // #7524 H1: a write into `file` the machine config did not select.
            SecretsError::FileBackendNotSelected => Self::FileBackendNotSelected,
            SecretsError::BackendNotEnabled { .. } => Self::BackendNotEnabled,
            SecretsError::DeadlineExceeded { .. } => Self::DeadlineExceeded,
            SecretsError::VaultNotVisible { .. } => Self::VaultNotVisible,
            // #11429: a Keychain time-out is an access prompt or an ACL
            // mismatch; any other backend keeps the generic kind.
            SecretsError::Timeout { backend, .. } if backend == crate::api::BackendId::KEYCHAIN => {
                Self::KeychainAccessPrompt
            }
            SecretsError::Timeout { .. } => Self::BackendTimeout,
            // #10459: the store raises it only for a per-key deny.
            SecretsError::AgentUseRefused { .. } => Self::AgentKeyDenied,
            // #7525: `resolve_env` wraps a refusal in `EnvResolution`; keep it
            // a refusal on the wire.
            SecretsError::EnvResolution { source, .. }
                if matches!(*source, SecretsError::AgentUseRefused { .. }) =>
            {
                Self::AgentKeyDenied
            }
            // #9328: likewise an out-of-scope pinned reference.
            SecretsError::EnvResolution { source, .. }
                if matches!(*source, SecretsError::VaultOutOfScope { .. }) =>
            {
                Self::VaultOutOfScope
            }
            SecretsError::EnvResolution { .. } => Self::EnvResolutionFailed,
            SecretsError::InvalidEnvEntry { .. } => Self::InvalidEnvEntry,
            SecretsError::DotenvSyntax { .. } => Self::DotenvSyntax,
            // Exhaustive on purpose: inside this crate `#[non_exhaustive]` does
            // not apply, so a new `SecretsError` variant fails the build here
            // until it is given a kind.
            SecretsError::HomeUnavailable => Self::HomeUnavailable,
            // #10386: a deny change whose write-ahead record failed.
            SecretsError::AuditUnavailable => Self::AuditUnavailable,
            // #10589: a server with no GUI session access to the Keychain.
            SecretsError::KeychainNoSession { .. } => Self::KeychainNoSession,
        }
    }
}
