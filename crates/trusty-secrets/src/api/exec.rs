//! Request and response types for the exec-grant methods (DOC-74 §15.8,
//! #9070 slice 2).
//!
//! Why: `tm secrets exec` registers a grant with `secrets.grant`, the granted
//! child reads values with `secrets.resolve`, and tm removes the grant with
//! `secrets.revoke`. The Rust client (S9) and the Python and npm clients
//! (S10) speak the same shapes, so they live with the other `api` types.
//! What: one request/response pair per method. A token is plain text on the
//! wire; every type that carries one has a `Debug` that redacts it, and
//! [`ResolveResponse`]'s value is a [`SecretValue`], whose `Debug` redacts.
//! `secrets.grant` takes `project` beside its fields, as every S2 method
//! does; `secrets.resolve` and `secrets.revoke` take none, because the grant
//! already names its project.
//! Test: `api_exec_grant_types_redact_tokens_and_values`,
//! `api_exec_grant_requests_match_the_wire_shape`.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::api::{SecretKey, SecretValue, SiteOrigin, VaultName};

/// The variable that names the inherited fd carrying the grant token.
///
/// Why: Architect ruling 2026-10-10 Q1 — for tier 3 the token stays on an
/// inherited fd; only its number goes in the environment. tm sets it and
/// every client reads it, so the name lives here once (#9071); tm's
/// `exec_tests.rs` pins tm to it.
/// Test: `granted_client_resolves_through_the_real_binary`.
pub const TOKEN_FD_ENV: &str = "TRUSTY_SECRETS_TOKEN_FD";

/// `secrets.grant` request, beside `project`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct ExecGrantRequest {
    /// The granted child's pid; it and its descendants may resolve.
    pub child_pid: u32,
    /// The keys the child may resolve. Must not be empty.
    pub keys: BTreeSet<SecretKey>,
    /// The requested lifetime in seconds; the server caps it.
    pub ttl_secs: u64,
    /// Remove the grant on its first successful resolve.
    #[serde(default)]
    pub one_shot: bool,
    /// The one site the values are for (#14196). The server refuses the
    /// grant unless the account's `secrets.header_sites` lists it for every
    /// key, and the grant then opens only for a resolve naming the same
    /// site. Absent (and not written) for any other use.
    // A server older than this field refuses the request: `invalid_params`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<SiteOrigin>,
}

impl ExecGrantRequest {
    /// A reusable grant of `keys` to `child_pid` for `ttl_secs`.
    pub fn new(child_pid: u32, keys: impl IntoIterator<Item = SecretKey>, ttl_secs: u64) -> Self {
        Self {
            child_pid,
            keys: keys.into_iter().collect(),
            ttl_secs,
            one_shot: false,
            destination: None,
        }
    }

    /// The same request, for values that go to `origin` only (#14196).
    pub fn for_destination(mut self, origin: SiteOrigin) -> Self {
        self.destination = Some(origin);
        self
    }

    /// The same request, removed after its first successful resolve.
    pub fn one_shot(mut self) -> Self {
        self.one_shot = true;
        self
    }
}

/// `secrets.grant` response. `Debug` redacts the token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ExecGrantResponse {
    /// The token to hand the child, on an inherited fd whose number is in
    /// [`TOKEN_FD_ENV`] (#9071).
    pub token: String,
    /// Expiry, in seconds since the Unix epoch.
    pub expires_at: u64,
    /// The lifetime granted, after the server's cap.
    pub ttl_secs: u64,
}

impl fmt::Debug for ExecGrantResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExecGrantResponse")
            .field("token", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .field("ttl_secs", &self.ttl_secs)
            .finish()
    }
}

/// `secrets.resolve` request. `Debug` redacts the token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct ResolveRequest {
    /// The grant token from the child's environment.
    pub token: String,
    /// The key to read.
    pub key: SecretKey,
    /// The site the value is for (#14196): it must equal the grant's own
    /// destination, absent included, and still be listed for the key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<SiteOrigin>,
}

impl ResolveRequest {
    /// A request to read `key` under `token`.
    pub fn new(token: impl Into<String>, key: SecretKey) -> Self {
        Self {
            token: token.into(),
            key,
            destination: None,
        }
    }

    /// The same request, for a value that goes to `origin` (#14196).
    pub fn for_destination(mut self, origin: SiteOrigin) -> Self {
        self.destination = Some(origin);
        self
    }
}

impl fmt::Debug for ResolveRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolveRequest")
            .field("token", &"<redacted>")
            .field("key", &self.key)
            .field("destination", &self.destination)
            .finish()
    }
}

/// `secrets.resolve` response: the only response that carries a value.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ResolveResponse {
    /// The key read.
    pub key: SecretKey,
    /// The value; `Debug` redacts it.
    pub value: SecretValue,
}

/// `secrets.revoke` request. `Debug` redacts the token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct RevokeRequest {
    /// The grant token to remove.
    pub token: String,
}

impl RevokeRequest {
    /// A request to remove the grant `token` names.
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
        }
    }
}

impl fmt::Debug for RevokeRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RevokeRequest")
            .field("token", &"<redacted>")
            .finish()
    }
}

/// `secrets.revoke` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RevokeResponse {
    /// Whether a live grant matched the token.
    pub revoked: bool,
}

/// `secrets.unlock` response (#10524).
///
/// What: how long the new unlock grant lives; never a value or a token.
/// Unlock and `secrets.lock` take no params beyond the client's `project`,
/// which the server ignores.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct UnlockResponse {
    /// Seconds until the grant expires, unless it drops sooner.
    pub expires_in_secs: u64,
    /// Whether the grant holds the vault blob, so no Keychain read prompts
    /// (#10524); `false` in the per-item layout, before `tm secrets migrate`.
    #[serde(default)]
    pub blob_held: bool,
}

/// `secrets.lock` response (#10524).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct LockResponse {
    /// Whether a live unlock grant was dropped.
    pub locked: bool,
}

/// `secrets.set_agents_may_use` request, beside `project` (#9070 slice 3).
///
/// Why: DOC-74 §15.8 — a key's agent deny is changed through the socket,
/// so the server can judge the caller's ancestry and audit the change.
/// #10386: `allowed: false` writes the deny, `allowed: true` removes it.
/// What: the same shape as `secrets.set`, with `allowed` in place of the
/// value. It carries no secret.
/// Test: `api_set_agents_may_use_request_matches_the_wire_shape`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct SetAgentsMayUseRequest {
    /// The vault that holds the key.
    pub vault: VaultName,
    /// The key whose deny changes.
    pub key: SecretKey,
    /// `true` removes the key's agent deny, `false` writes it (#10386).
    pub allowed: bool,
}

impl SetAgentsMayUseRequest {
    /// A request to allow (`true`) or deny (`false`) agents `key` in `vault`.
    pub fn new(vault: VaultName, key: SecretKey, allowed: bool) -> Self {
        Self {
            vault,
            key,
            allowed,
        }
    }
}

/// `secrets.set_agents_may_use` response: `allowed` as set (#10386).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SetAgentsMayUseResponse {
    /// The vault that holds the key.
    pub vault: VaultName,
    /// The key whose flag changed.
    pub key: SecretKey,
    /// The flag's value now.
    pub allowed: bool,
}
