//! The params and results of the `scope.*` socket methods (#14699).
//!
//! Why: the memory daemon codes against these shapes from another crate,
//! with no compile-time link, so they are fixed here once and pinned by
//! round-trip tests.
//! What: one params and one result type per method. Unknown fields are
//! refused. Times are RFC 3339 UTC strings.
//! Test: `wire_shapes_are_the_frozen_contract`.

use serde::{Deserialize, Serialize};

/// `scope.binding_lookup`.
pub const METHOD_BINDING_LOOKUP: &str = "scope.binding_lookup";
/// `scope.grant_issue`.
pub const METHOD_GRANT_ISSUE: &str = "scope.grant_issue";
/// `scope.grant_revoke`.
pub const METHOD_GRANT_REVOKE: &str = "scope.grant_revoke";
/// `scope.grant_check`.
pub const METHOD_GRANT_CHECK: &str = "scope.grant_check";
/// `scope.grant_list`: the caller's own live grants (`tm scope grants`).
pub const METHOD_GRANT_LIST: &str = "scope.grant_list";

/// One process of a caller's ancestry, nearest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChainEntry {
    /// The pid.
    pub pid: u32,
    /// Its start time in microseconds since the Unix epoch, on every target
    /// (`ProcessTable::start_unix_micros`); never Linux clock ticks. See #14699.
    pub start_time_us: u64,
}

/// `scope.binding_lookup` params.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LookupParams {
    /// The ancestry, nearest process first.
    pub chain: Vec<ChainEntry>,
}

/// `scope.binding_lookup` result: `{bound: false}`, or the bound session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookupResult {
    /// Whether a chain entry is a live registered session root.
    pub bound: bool,
    /// The matched root's pid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_pid: Option<u32>,
    /// The matched root's start time, as sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_start_time_us: Option<u64>,
    /// The session id (a UUID).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// `pm`, `worker`, `micro`, `supervisor`, `supervisor_aux` or `unknown`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_kind: Option<String>,
    /// The palace resolved at spawn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub palace_id: Option<String>,
}

impl LookupResult {
    /// `{bound: false}`.
    pub fn unbound() -> Self {
        Self {
            bound: false,
            root_pid: None,
            root_start_time_us: None,
            session_id: None,
            session_kind: None,
            palace_id: None,
        }
    }
}

/// `scope.grant_issue` params. The issuer is never a param.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IssueParams {
    /// The session the grant is for.
    pub grantee_session_id: String,
    /// The palace it opens.
    pub target_palace_id: String,
    /// `["read"]` or `["read","write"]`.
    pub verbs: Vec<String>,
    /// The asked-for life; capped at eight hours.
    pub ttl_secs: u64,
}

/// `scope.grant_issue` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueResult {
    /// The new grant's id.
    pub grant_id: String,
    /// When it expires, RFC 3339 UTC.
    pub expires_at: String,
}

/// `scope.grant_revoke` params.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RevokeParams {
    /// The grant to revoke.
    pub grant_id: String,
}

/// `scope.grant_revoke` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokeResult {
    /// Always `true`; a refusal is an error frame.
    pub revoked: bool,
    /// The revoked grant.
    pub grant_id: String,
}

/// `scope.grant_check` params.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CheckParams {
    /// The session asking to reach `palace_id`.
    pub session_id: String,
    /// The palace.
    pub palace_id: String,
    /// `read` or `write`.
    pub verb: String,
}

/// `scope.grant_check` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckResult {
    /// Whether a live grant allows the access.
    pub allowed: bool,
    /// The grant that allows it; `null` when not allowed.
    pub grant_id: Option<String>,
}

impl CheckResult {
    /// `{allowed: false, grant_id: null}`.
    pub fn denied() -> Self {
        Self {
            allowed: false,
            grant_id: None,
        }
    }
}

/// `scope.grant_list` params: none. Absent, `null` or any value is accepted.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct ListParams;

impl<'de> Deserialize<'de> for ListParams {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        serde::de::IgnoredAny::deserialize(de)?;
        Ok(Self)
    }
}

/// One grant in `scope.grant_list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantView {
    /// The grant id.
    pub grant_id: String,
    /// The grantee session.
    pub grantee_session_id: String,
    /// The palace.
    pub target_palace_id: String,
    /// The verbs.
    pub verbs: Vec<String>,
    /// When it was issued, RFC 3339 UTC.
    pub issued_at: String,
    /// When it expires, RFC 3339 UTC.
    pub expires_at: String,
}

/// `scope.grant_list` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListResult {
    /// The caller's live grants, oldest first.
    pub grants: Vec<GrantView>,
}

/// `at` as RFC 3339 UTC, whole seconds.
pub fn rfc3339(at: std::time::SystemTime) -> String {
    chrono::DateTime::<chrono::Utc>::from(at).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}
