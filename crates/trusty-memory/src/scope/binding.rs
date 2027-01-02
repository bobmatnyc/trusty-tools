//! Where a caller's session binding and its grants come from (#14699).
//!
//! Why: the binding (which tm session root sits above the caller, and its
//! palace) and the grants are tm's to answer, never the caller's to claim.
//! Behind a trait so a test supplies a fake and the daemon the tm client
//! ([`super::TmBindingSource`]).
//! What: [`BindingSource`] with the two wire calls, their answer shapes and
//! [`BindingError`]. Every error classifies the caller Unknown.
//! Test: `scope::tests` (`grant_*`, `fail_open_tm_*`).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use super::{Access, ChainLink};

/// tm's method: which session root, if any, sits on this ancestry.
pub const METHOD_BINDING_LOOKUP: &str = "scope.binding_lookup";
/// tm's method: whether a session holds a grant for a palace and verb.
pub const METHOD_GRANT_CHECK: &str = "scope.grant_check";

/// The answer to `scope.binding_lookup`.
///
/// What: `bound: false` carries no other field. `bound: true` carries the
/// root and the palace tm resolved at spawn. `rebound` is set by the client,
/// never read off the wire: true when the tm daemon's identity changed before
/// this answer was learned.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BindingAnswer {
    /// Whether a tm session root was found on the chain.
    pub bound: bool,
    /// The root's pid.
    #[serde(default)]
    pub root_pid: Option<u32>,
    /// The root's start time, microseconds since the Unix epoch.
    #[serde(default)]
    pub root_start_time_us: Option<u64>,
    /// The tm session id.
    #[serde(default)]
    pub session_id: Option<String>,
    /// The tm session kind.
    #[serde(default)]
    pub session_kind: Option<String>,
    /// The palace tm resolved for the session at spawn.
    #[serde(default)]
    pub palace_id: Option<String>,
    /// Learned after a change of the tm daemon's pid or start time.
    #[serde(skip)]
    pub rebound: bool,
}

/// The answer to `scope.grant_check`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GrantAnswer {
    /// Whether the session may use the verb on the palace.
    pub allowed: bool,
    /// The grant that allowed it.
    #[serde(default)]
    pub grant_id: Option<String>,
}

/// Why a binding or grant answer could not be had. Each one is Unknown.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum BindingError {
    /// No answer within the client's bound.
    #[error("tm lookup timed out")]
    Timeout,
    /// The tm socket could not be dialled.
    #[error("tm unreachable: {0}")]
    Unreachable(String),
    /// tm answered with a JSON-RPC error.
    #[error("tm refused: {0}")]
    Refused(String),
    /// The server is not the tm daemon (peer pid or executable).
    #[error("tm identity: {0}")]
    Identity(String),
    /// The answer did not decode.
    #[error("tm answer malformed: {0}")]
    Malformed(String),
}

/// The source of bindings and grants.
///
/// Why: see the module docs.
/// What: `binding_lookup` takes the ancestry nearest first; `grant_check`
/// takes the session tm named, an alias-resolved palace and a verb.
/// Test: `grant_for_read_allows_recall_only_for_its_session`.
#[async_trait]
pub trait BindingSource: Send + Sync + 'static {
    /// `scope.binding_lookup {chain}`.
    async fn binding_lookup(&self, chain: &[ChainLink]) -> Result<BindingAnswer, BindingError>;

    /// `scope.grant_check {session_id, palace_id, verb}`.
    async fn grant_check(
        &self,
        session_id: &str,
        palace_id: &str,
        verb: Access,
    ) -> Result<GrantAnswer, BindingError>;
}
