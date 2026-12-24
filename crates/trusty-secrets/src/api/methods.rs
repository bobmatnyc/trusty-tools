//! Request and response types for the `secrets.*` methods (DOC-74 §15.2).
//!
//! Why: the console bridge and `tm` both speak these methods, and the bridge
//! depends on the `api` feature only. The types live here so both sides
//! share one definition and one set of validation rules.
//! What: one request/response pair per S1-shaped method. Name fields use the
//! validated newtypes, so a bad name fails at deserialization. Requests deny
//! unknown fields. `secrets.doctor` is not here. The server side is S2; the
//! exec-grant methods `secrets.grant`, `secrets.resolve` and
//! `secrets.revoke` are S8 (#9070), in `exec.rs` beside this file.
//!
//! Every request, every response, [`ScopeKind`] and [`SetOutcome`] are
//! `#[non_exhaustive]`. Build a request with its `new` constructor, read a
//! response through serde, and give a `match` on either enum a wildcard arm,
//! so a field or variant added in a patch release does not break callers. A
//! new response field takes a serde default; the wire rule for a new request
//! field is in the crate docs, "Compatibility".
//! Test: `api_requests_fail_closed_on_bad_names_and_unknown_fields`,
//! `api_debug_of_value_carrying_types_hides_the_value`,
//! `api_request_constructors_match_the_wire_shape`.

use serde::{Deserialize, Serialize};

use super::{BackendId, SecretKey, SecretValue, VaultName};

// #9070: the exec-grant request and response types.
#[path = "exec.rs"]
mod exec;
pub use exec::{
    ExecGrantRequest, ExecGrantResponse, LockResponse, ResolveRequest, ResolveResponse,
    RevokeRequest, RevokeResponse, SetAgentsMayUseRequest, SetAgentsMayUseResponse, TOKEN_FD_ENV,
    UnlockResponse,
};

// #10524: the vault blob migration's request and response.
#[path = "migrate.rs"]
mod migrate;
pub use migrate::{MigrateRequest, MigrateResponse, MigrateStep};

// #10998: the source locator of a named copy.
#[path = "copy_source.rs"]
mod copy_source;
pub use copy_source::{CopySource, KeychainLabel, MAX_KEYCHAIN_LABEL_LEN};

// #14103: the per-store outcome of a mirrored `set`.
#[path = "dual.rs"]
mod dual;
pub use dual::{BackendResult, StoreOutcome, reason};

// #14103: vault organization preview and scoped apply (design §2.9).
#[path = "vault_org.rs"]
mod vault_org;
pub use vault_org::{
    ApplyResult, VaultApplyRequest, VaultApplyResponse, VaultApplyRow, VaultPreviewRequest,
    VaultPreviewResponse, VaultRow, VaultScope, VaultStatus, vault_reason,
};

/// Method names.
pub mod method {
    /// List the owner and project scopes a caller can pick.
    pub const SCOPES: &str = "secrets.scopes";
    /// List the keys in one vault.
    pub const LIST: &str = "secrets.list";
    /// Upsert one key.
    pub const SET: &str = "secrets.set";
    /// Remove one key.
    pub const DELETE: &str = "secrets.delete";
    /// Copy keys into this project's vault: between backends, or one key
    /// from a named source (#10998).
    pub const COPY: &str = "secrets.copy";
    /// Register an exec grant and return its token (DOC-74 §15.8, #9070).
    pub const GRANT: &str = "secrets.grant";
    /// Return one value to an exec-granted caller; the only value-returning
    /// method (DOC-74 §15.2).
    pub const RESOLVE: &str = "secrets.resolve";
    /// Remove an exec grant.
    pub const REVOKE: &str = "secrets.revoke";
    /// Write or remove one key's agent deny (DOC-74 §15.8, #9070, #10386).
    pub const SET_AGENTS_MAY_USE: &str = "secrets.set_agents_may_use";
    /// Mint a main-thread ticket for one Architect call (#10459, DOC-86 §2).
    pub const TICKET_MINT: &str = "secrets.ticket.mint";
    /// Void a session's pending tickets (#10459, DOC-86 §2).
    pub const TICKET_VOID: &str = "secrets.ticket.void";
    /// Whether a ticket is pending (#10459, DOC-86 §4).
    pub const TICKET_PENDING: &str = "secrets.ticket.pending";
    /// The one entry `trusty-secrets remote-gate` uses: an inner `resolve`
    /// or `doctor` verb (#11464, owner ruling D3a).
    pub const GATE: &str = "secrets.gate";
    /// Open the 8 h unlock grant (#10524).
    pub const UNLOCK: &str = "secrets.unlock";
    /// Drop the unlock grant (#10524).
    pub const LOCK: &str = "secrets.lock";
    /// Move Keychain items into the vault blob, or back (#10524).
    pub const MIGRATE: &str = "secrets.migrate";
    /// List, per trusty vault in scope, whether 1Password has it (#14103).
    pub const VAULT_PREVIEW: &str = "secrets.vault_preview";
    /// Create the selected missing 1Password vaults of one preview (#14103).
    pub const VAULT_APPLY: &str = "secrets.vault_apply";
}

/// Which kind of scope a vault serves (DOC-74 §15.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ScopeKind {
    /// `trusty/<owner>/<repo>`, or a `secrets.vault` override.
    Project,
    /// `trusty/<owner>`.
    Owner,
}

/// One pickable scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ScopeInfo {
    /// Project or owner.
    pub kind: ScopeKind,
    /// The vault that scope reads and writes.
    pub vault: VaultName,
}

/// `secrets.scopes` response, project scope first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ScopesResponse {
    /// The scopes, in resolution order.
    pub scopes: Vec<ScopeInfo>,
}

/// Per-key metadata. Never carries characters of the value.
///
/// Why: DOC-74 §15.6 — `list` shows length and `updated_at` only.
/// What: the index row's name, length and time, plus the backend's agents
/// flag, as they cross the wire.
/// Test: `store_list_reports_length_and_time_never_characters`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct KeyMeta {
    /// The key name.
    pub name: SecretKey,
    /// Value length in characters.
    pub length: usize,
    /// Last write, in seconds since the Unix epoch.
    pub updated_at: u64,
    /// Whether `exec` may inject this key into a Claude Code process tree
    /// (DOC-74 §15.8). #10386: `true` unless the backend holds the key's
    /// agent deny item; default `true`. Never taken from the index row (#9070).
    pub agents_may_use: bool,
    /// Whether the key is push-only for agents (#10998): no agent may read
    /// it, a push may send it. The backend's mark, never the index row;
    /// `false` from a server older than the mark.
    #[serde(default)]
    pub agents_push_only: bool,
}

/// `secrets.list` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct ListRequest {
    /// The vault to list.
    pub vault: VaultName,
}

impl ListRequest {
    /// A request to list `vault`.
    pub fn new(vault: VaultName) -> Self {
        Self { vault }
    }
}

/// `secrets.list` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ListResponse {
    /// The vault listed.
    pub vault: VaultName,
    /// Its keys, sorted by name.
    pub keys: Vec<KeyMeta>,
}

/// `secrets.set` request. The only request that carries a value.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct SetRequest {
    /// The vault to write.
    pub vault: VaultName,
    /// The key to write.
    pub key: SecretKey,
    /// The value; `Debug` redacts it.
    pub value: SecretValue,
}

impl SetRequest {
    /// A request to write `value` under `key` in `vault`.
    pub fn new(vault: VaultName, key: SecretKey, value: SecretValue) -> Self {
        Self { vault, key, value }
    }
}

/// Whether `set` created or replaced a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SetOutcome {
    /// The key did not exist.
    New,
    /// The key existed and was replaced.
    Updated,
    /// Nothing was written: a mirrored set stopped before its first write
    /// (#14103); `backends` says which store stopped it and why.
    Stopped,
}

/// `secrets.set` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SetResponse {
    /// New or updated.
    pub outcome: SetOutcome,
    /// `mask_secret` output, shown once as the set confirmation.
    pub masked: String,
    /// #14103: one row per store when the set was mirrored to 1Password;
    /// empty, and then not written, for a single-store set.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub backends: Vec<BackendResult>,
    /// #14103: `true` when the two stores now disagree, or a copy was left
    /// out, and the owner must reconcile them by hand. Not written when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reconciliation_needed: bool,
}

/// `secrets.delete` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct DeleteRequest {
    /// The vault.
    pub vault: VaultName,
    /// The key to remove.
    pub key: SecretKey,
}

impl DeleteRequest {
    /// A request to remove `key` from `vault`.
    pub fn new(vault: VaultName, key: SecretKey) -> Self {
        Self { vault, key }
    }
}

/// `secrets.delete` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DeleteResponse {
    /// Whether any backend or the index held the key.
    pub removed: bool,
}

/// `secrets.copy` request: keys into this project's vault, from a backend.
///
/// Why: DOC-74 §13 Q6 — the destination is always the caller's own project
/// vault; the request names no destination vault. #10998 (owner ruling
/// 2026-11-10) relaxes the source side: with `source` set, the one key is
/// read from a named Keychain item or trusty vault key, which may be the
/// owner vault or another project's.
/// What: without `source`, `keys` (or every indexed key) are copied under
/// their own names from the project vault on `from_backend`. With `source`,
/// `keys` holds exactly one name, the destination key.
/// Test: `api_request_constructors_match_the_wire_shape`,
/// `api_copy_request_without_source_keeps_the_old_wire_shape`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct CopyRequest {
    /// Source backend.
    pub from_backend: BackendId,
    /// Destination backend.
    pub to_backend: BackendId,
    /// Keys to copy; empty means every indexed key. With `source`, exactly
    /// one: the destination key.
    #[serde(default)]
    pub keys: Vec<SecretKey>,
    /// Where the one key is read, when not this project's vault (#10998).
    /// `None` keeps the pre-#10998 copy and is not written on the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<CopySource>,
}

impl CopyRequest {
    /// A request to copy every indexed key from `from_backend` to
    /// `to_backend`; narrow it with [`CopyRequest::with_keys`].
    ///
    /// What: `keys` starts empty, the same value the wire decodes when the
    /// field is omitted.
    /// Test: `api_request_constructors_match_the_wire_shape`.
    pub fn new(from_backend: BackendId, to_backend: BackendId) -> Self {
        Self {
            from_backend,
            to_backend,
            keys: Vec::new(),
            source: None,
        }
    }

    /// Copy one value from `source` into this project's vault as `key`
    /// (#10998).
    ///
    /// What: sets `source` and makes `keys` exactly `[key]`.
    /// Test: `api_copy_source_round_trips_and_refuses_bad_labels`.
    pub fn from_source(mut self, source: CopySource, key: SecretKey) -> Self {
        self.source = Some(source);
        self.keys = vec![key];
        self
    }

    /// Copy only `keys`. An empty list means every indexed key.
    pub fn with_keys(mut self, keys: impl IntoIterator<Item = SecretKey>) -> Self {
        self.keys = keys.into_iter().collect();
        self
    }
}

/// `secrets.copy` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CopyResponse {
    /// Keys copied.
    pub copied: Vec<SecretKey>,
    /// Keys that failed.
    pub failed: Vec<SecretKey>,
}
