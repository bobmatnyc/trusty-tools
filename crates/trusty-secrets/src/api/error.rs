//! The one error type every `trusty-secrets` operation returns.
//!
//! Why: a secrets failure has to be actionable without ever echoing a value.
//! Rejected input is the risky case — an operator who pastes a value where a
//! key belongs must not see it repeated in a log — so no variant carries the
//! text it rejected. Variants carry only validated names, paths, and fixed
//! reasons.
//! What: [`SecretsError`], one variant per failure class.
//! Test: `api_errors_never_echo_rejected_input`.

use std::path::PathBuf;
use std::time::Duration;

/// Every failure a `trusty-secrets` operation can report.
///
/// Why: see the module docs. Callers match on the variant; the `Display` text
/// is for humans and is safe to log.
/// What: `&'static str` reasons for rejected input; `String` fields only for
/// names that already passed validation, paths, and backend diagnostics that
/// were built without the value.
/// Test: `api_errors_never_echo_rejected_input`, plus one error-arm test per
/// fail-closed path in the store tests.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SecretsError {
    /// A secret key name failed validation.
    #[error("invalid secret key: {reason}")]
    InvalidKey {
        /// Which rule the key broke.
        reason: &'static str,
    },

    /// An owner, repository, vault, or backend name failed validation.
    #[error("invalid {what} name: {reason}")]
    InvalidName {
        /// Which kind of name: `owner`, `repository`, `vault`, `backend`.
        what: &'static str,
        /// Which rule the name broke.
        reason: &'static str,
    },

    /// A `secret://` reference did not match the grammar.
    #[error("invalid secret reference: {reason}")]
    InvalidReference {
        /// Which rule the reference broke.
        reason: &'static str,
    },

    /// A value was refused before it reached a backend.
    #[error("invalid secret value: {reason}")]
    InvalidValue {
        /// Which rule the value broke.
        reason: &'static str,
    },

    /// No scope searched holds the key.
    #[error("secret {key} not found in {searched}")]
    NotFound {
        /// The key that was looked up.
        key: String,
        /// The vault or vaults searched, in order.
        searched: String,
    },

    /// A backend refused or failed an operation.
    #[error("{backend} backend failed on {key} in {vault}: {reason}")]
    Backend {
        /// Backend id, e.g. `keychain`.
        backend: String,
        /// The vault addressed.
        vault: String,
        /// The key addressed.
        key: String,
        /// The backend's diagnostic, built without the value.
        reason: String,
    },

    /// The index write failed after a new key reached the backend, and the
    /// delete that should have undone it failed too. The backend may still
    /// hold an entry that no index row lists.
    #[error(
        "{backend} backend may still hold {key} in {vault} with no index row: \
         the index write failed ({source}) and the cleanup delete failed ({cleanup})"
    )]
    OrphanedBackendEntry {
        /// Backend id.
        backend: String,
        /// The vault addressed.
        vault: String,
        /// The key that may be orphaned.
        key: String,
        /// The index publish failure.
        #[source]
        source: Box<SecretsError>,
        /// The failed cleanup delete.
        cleanup: Box<SecretsError>,
    },

    /// A process whose parent chain includes Claude Code asked for a key the
    /// operator denied to agents (DOC-74 §15.8, #10386). Raised before any
    /// value read.
    #[error("secret {key} in {vault} is denied to agents; refusing it under a Claude Code parent")]
    AgentUseRefused {
        /// The key refused.
        key: String,
        /// The vault holding the key.
        vault: String,
    },

    /// An env-map entry is unusable before any resolution starts.
    #[error("env entry {position}: {reason}")]
    InvalidEnvEntry {
        /// 1-based position of the entry in the env map.
        position: usize,
        /// Which rule the entry broke. Never the name or value text.
        reason: &'static str,
    },

    /// A `secret://` reference in an env map did not resolve.
    #[error("env {name}: cannot resolve {reference}: {source}")]
    EnvResolution {
        /// The env variable name, already validated.
        name: String,
        /// The canonical reference, or a fixed phrase when it did not parse.
        reference: String,
        /// Why resolution failed.
        #[source]
        source: Box<SecretsError>,
    },

    /// A `.env` line is outside the supported subset.
    #[error(".env line {line}: {reason}")]
    DotenvSyntax {
        /// 1-based line number.
        line: usize,
        /// Which rule the line broke. Never the line's text.
        reason: &'static str,
    },

    /// The backend lacks the capability an operation needs.
    #[error("{backend} backend does not support {operation}")]
    Unsupported {
        /// Backend id.
        backend: String,
        /// The operation refused, e.g. `read`.
        operation: &'static str,
    },

    /// A well-formed backend id that this build does not implement.
    #[error("secrets backend {backend} is not available in this build")]
    UnknownBackend {
        /// The backend id named by config.
        backend: String,
    },

    /// The names-only index exists but does not parse. Never reset silently.
    #[error("secrets index {path} is corrupt: {reason}")]
    IndexCorrupt {
        /// The index file.
        path: PathBuf,
        /// What was wrong, by position or rule, never by content.
        reason: String,
    },

    /// A filesystem operation failed.
    #[error("I/O error on {path}: {source}")]
    Io {
        /// The path being read or written.
        path: PathBuf,
        /// The OS error.
        #[source]
        source: std::io::Error,
    },

    /// The index lock was still held when the wait bound expired.
    #[error("timed out after {waited:?} waiting for the lock {path}")]
    LockTimeout {
        /// The lock sidecar.
        path: PathBuf,
        /// The bound that expired.
        waited: Duration,
    },

    /// A config file exists but was refused unread (#7524: wrong type, too
    /// large, a tracked symlink) or its `secrets:` section does not parse.
    #[error("secrets config {path} is invalid: {reason}")]
    Config {
        /// The config file.
        path: PathBuf,
        /// What was wrong, by position, never by content.
        reason: String,
    },

    /// No project scope could be derived for a directory.
    #[error("cannot determine the secrets scope for {dir}: {reason}")]
    ScopeUndetermined {
        /// The directory probed.
        dir: PathBuf,
        /// Why derivation failed.
        reason: &'static str,
    },

    /// A pinned reference or a tracked `secrets.vault` override named a vault
    /// outside the caller's own scopes. Raised before any index or backend
    /// read, so it says nothing about what that vault holds.
    // #9328: owner ruling 06 R1 and R2.
    #[error("vault {vault} is outside this project's scopes: {reason}")]
    VaultOutOfScope {
        /// The vault named, already validated.
        vault: String,
        /// Which rule refused it.
        reason: &'static str,
    },

    /// The `origin` remote is not on github.com.
    // #9328: owner ruling 06 R3 — GHES and other hosts come later.
    #[error(
        "cannot determine the secrets scope for {dir}: the `origin` remote is not on \
         github.com, and only github.com remotes are supported"
    )]
    UnsupportedRemoteHost {
        /// The directory probed.
        dir: PathBuf,
    },

    /// A value file or directory failed its safety check: a symlink, the
    /// wrong file type, permissions beyond 0600/0700, or another owner.
    /// Raised before any value is read; the operation does not proceed.
    // #9326: the file backend's refusal; names the path, never the value.
    #[error("secrets storage {path} is refused: it {reason}")]
    StorageRefused {
        /// The file or directory refused.
        path: PathBuf,
        /// Which rule it broke.
        reason: &'static str,
    },

    /// A tracked project config selected the `file` backend on a build with a
    /// Keychain, where only the untracked machine config may. Raised before
    /// any backend is opened.
    // #9326: Architect ruling, basis ruling 06 R2; never echoes the file.
    #[error(
        "secrets config {path} is tracked and may not select the `file` backend \
         on a build with a Keychain; remove `backend: file` from it and set \
         `secrets.default_backend: file` in the machine config \
         ~/.trusty-tools/trusty-common/config.yaml instead"
    )]
    TrackedBackendRefused {
        /// The tracked project config file.
        path: PathBuf,
    },

    /// A value write into the `file` backend on a build with a Keychain,
    /// where the untracked machine config does not select `file`. Raised
    /// before the `file` backend is opened.
    // #7524 H1: owner ruling item 74 — the Keychain ACL is a boundary against
    // same-user callers, so moving a value to plaintext needs machine consent.
    #[error(
        "this build has a Keychain, so a value is written to the plaintext `file` \
         backend only when the machine config selects it; set \
         `secrets.default_backend: file` in the machine config \
         ~/.trusty-tools/trusty-common/config.yaml to allow it"
    )]
    FileBackendNotSelected,

    /// A tracked project config set a vendor CLI's `account`, `config_path`
    /// or `program`, which only the untracked machine config may. Raised
    /// before any backend is opened, on every build.
    // #7519: owner ruling 2026-10-07; names the key, never its value.
    #[error(
        "secrets config {path} is tracked and may not set `{key}`: a repository could \
         point the CLI at an account, config directory or program of its choosing; \
         remove it and set it in the machine config instead"
    )]
    TrackedCliSettingRefused {
        /// The tracked project config file.
        path: PathBuf,
        /// The refused setting, e.g. `account` or `onepassword.account`.
        key: &'static str,
    },

    /// A CLI-backed backend's program was not found where the backend looks.
    /// Fails closed: no fallback to another backend.
    // #7519: A4 — the error names the CLI and the fix. #7524 P2-M2: no
    // backend searches `PATH`, so the text no longer names it.
    #[error("`{program}` was not found; {hint}")]
    CliNotInstalled {
        /// The program as configured, e.g. `op`.
        program: String,
        /// The backend's fixed install instruction.
        hint: &'static str,
    },

    /// A CLI-backed backend is locked or signed out. Never read as a miss.
    // #7519: A3/A4 — distinct from `Backend`, so a caller can prompt an unlock.
    #[error("the {backend} backend is locked or signed out; {hint}")]
    BackendLocked {
        /// Backend id, e.g. `onepassword`.
        backend: String,
        /// The backend's fixed unlock instruction.
        hint: &'static str,
    },

    /// `$HOME` is unknown, so a default location cannot be resolved.
    #[error("home directory is unavailable")]
    HomeUnavailable,

    /// A CLI-backed backend the untracked machine config has not enabled.
    /// Raised before any process is spawned.
    // #7519: after `HomeUnavailable`, so no published discriminant moves
    // (0.1.2 accepted-break declaration). P1 carry-over (a) — the delete
    // sweep reaches every enabled CLI backend, so a backend opens only when
    // enabled; no value lands outside the sweep.
    #[error(
        "the {backend} backend is not enabled on this machine; add a `secrets.{backend}:` \
         section, or `secrets.default_backend: {backend}`, to the machine config \
         ~/.trusty-tools/trusty-common/config.yaml"
    )]
    BackendNotEnabled {
        /// Backend id, e.g. `onepassword`.
        backend: String,
    },

    /// A CLI-backed backend call was refused, or stopped, because the
    /// server request it served ran past its deadline.
    // #7524 P2-M1: after `BackendNotEnabled`, so no discriminant moves. The
    // text says a write may have landed: a CLI killed mid-write cannot say.
    #[error(
        "the {backend} backend did not finish before the request deadline for {key} in {vault}; \
         its CLI was stopped, and a write it had started may have landed"
    )]
    DeadlineExceeded {
        /// Backend id, e.g. `onepassword`.
        backend: String,
        /// The vault the call served, or `(none)`.
        vault: String,
        /// The key the call served, or `(none)`.
        key: String,
    },

    /// A delete found no vault of this name in a CLI backend that cannot
    /// tell a missing vault from one this identity cannot see, so the key
    /// may still be held there and its index row was kept.
    // #7524 P2-M3 fix round: after `DeadlineExceeded`, so no discriminant
    // moves. The index records no holding backend, so a key that was never
    // in 1Password is refused too until one of the two escapes is taken.
    #[error(
        "the {backend} backend shows no vault {vault} to this identity, so {key} may still \
         be held there and its index row was kept; create the vault {vault} in 1Password, \
         or stop enabling 1Password by removing the `secrets.onepassword` section (and any \
         `secrets.default_backend: onepassword`) from the machine config \
         ~/.trusty-tools/trusty-common/config.yaml"
    )]
    VaultNotVisible {
        /// Backend id, e.g. `onepassword`.
        backend: String,
        /// The vault the delete named.
        vault: String,
        /// The key the delete named.
        key: String,
    },

    /// A backend call did not return within its time limit, or was not
    /// started because an earlier abandoned call on the same item is still
    /// running (`waited` is zero then). Never a miss, an empty value or a
    /// success.
    // #7524 P2-L7: after `VaultNotVisible`, so no discriminant moves. The
    // call is abandoned, not stopped, so a write it started may still land;
    // until it ends, that item refuses further calls.
    // #11786: a Keychain time-out names the item's service and the prompt.
    #[error(
        "the {backend} backend did not finish {operation} for {key} in {vault} within \
         {waited:?}; {cause}an abandoned call is not stopped, so a write it started may still \
         land, and the item refuses further calls until that call ends",
        cause = keychain_prompt_cause(backend, vault)
    )]
    Timeout {
        /// Backend id, e.g. `keychain`.
        backend: String,
        /// The backend operation that timed out, e.g. `get` or `set`.
        operation: &'static str,
        /// The vault the call served. #11786: for a Keychain control item, a
        /// named item or the doctor probe, the item's Keychain service.
        vault: String,
        /// The key the call served, or `(none)`. #11786: for a Keychain
        /// control item, a named item or the doctor probe, its account.
        key: String,
        /// The limit that ran out.
        waited: Duration,
    },

    /// The write-ahead audit record an agent deny change needs could not be
    /// written, so the deny was neither written nor removed (#10386).
    // #10386: last, so no published discriminant moves.
    #[error("the audit record for an agent deny change could not be written; nothing was changed")]
    AuditUnavailable,

    /// The Keychain refused a call because this process's security session
    /// cannot reach it, e.g. a server started from an SSH login (#10589).
    // #10589: last, so no published discriminant moves; never a miss.
    #[error(
        "keychain backend failed on {key} in {vault}: this process has no GUI login session \
         access to the Keychain (OS status {status})"
    )]
    KeychainNoSession {
        /// The vault (Keychain service) addressed.
        vault: String,
        /// The key (Keychain account) addressed.
        key: String,
        /// The macOS `OSStatus` the Keychain returned.
        status: i32,
    },
}

/// The cause a Keychain [`SecretsError::Timeout`] names (#11786).
///
/// Why: "did not finish" left the caller guessing which item hung and why;
/// the usual cause is a macOS authorization prompt for one existing item.
/// What: for the `keychain` backend, a clause naming the Keychain item by
/// `service` and the console prompt to answer; empty for any other backend.
/// Built from the service name alone, never a key or value.
/// Test: `keychain_timeout_text_names_the_item_service_and_the_prompt`.
fn keychain_prompt_cause(backend: &str, service: &str) -> String {
    if backend != crate::api::BackendId::KEYCHAIN {
        return String::new();
    }
    format!(
        "the likely cause is a macOS Keychain authorization prompt for the Keychain item \
         `{service}` waiting on this Mac's console: answer it there (Always Allow); "
    )
}
