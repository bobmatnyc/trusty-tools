//! Project scope for memory requests (#14699).
//!
//! Why: a caller must reach its own project's palace, plus the palaces tm has
//! granted it, and no other. Its tool arguments, environment, cwd, pin file
//! and git remote are all writable by the caller, so none of them decides
//! scope: the decision rests on the kernel-reported peer pid and on what the
//! tm daemon says about that process's ancestry.
//! What, in the order a request meets it:
//!   - [`chain`] walks the peer's ancestry, (pid, start time) per hop.
//!   - a [`BindingSource`] (tm, [`TmBindingSource`]) names the tm session
//!     root on that chain and its palace, and answers grants.
//!   - [`ScopeEngine::resolve`] classifies the caller once: [`CallerClass`]
//!     Bound, External (an allowlisted executable with no tm root above it,
//!     full access and audited, see #14699) or Unknown (everything
//!     else, including every read error).
//!   - [`ScopeEngine::decide`] and [`ScopeEngine::conclude`] judge one palace
//!     and verb and audit it; the daemon's router gate ([`ScopeAdmission`])
//!     refuses in enforce mode with [`ScopeDenied`]. #14699: the CLI opens no
//!     store, so it has no scope check of its own.
//!
//!   - [`RecallSequence`] orders recall (#14699): a Bound caller recalls one
//!     palace first and may widen (`memory_recall_all`) after a real miss
//!     there, with no further request; a timeout or an error opens nothing.
//!
//! In [`ScopeMode::Report`] every call keeps today's answer and a call enforce
//! would refuse is audited `would_deny`.
//! Test: `scope::tests`.

mod admission;
mod audit;
mod binding;
mod chain;
mod engine;
mod policy;
mod sequence;
mod state;
mod table;
mod tm_source;

#[cfg(test)]
mod fakes;
#[cfg(test)]
mod tests;

pub use admission::{SCOPE_PALACES_ARG, ScopeAdmission};
pub use audit::{AuditRecord, AuditSink, FileAudit, ROTATE_BYTES};
pub use binding::{
    BindingAnswer, BindingError, BindingSource, GrantAnswer, METHOD_BINDING_LOOKUP,
    METHOD_GRANT_CHECK,
};
pub use chain::{ChainLink, MAX_SCOPE_CHAIN};
pub use engine::ScopeEngine;
pub use policy::{SCOPE_AUDIT_FILE, SCOPE_CONFIG_FILE, ScopeMode, ScopePolicy};
pub use sequence::{
    RecallOutcome, RecallSequence, SCOPE_QUERY_HIT, SCOPE_SESSION_ARG, WIDEN_TTL, outcome_of,
    sequenced, tagged_session,
};
pub use state::StateScope;
pub use table::{Rule, classify_method, classify_tool};
pub use tm_source::TmBindingSource;

/// The JSON-RPC code a refused palace call answers: the not-found code.
pub const CODE_SCOPE_PALACE: i64 = crate::transport::CODE_NOT_FOUND;
/// The JSON-RPC code a refused call that names no palace answers.
pub const CODE_SCOPE_REFUSED: i64 = crate::transport::CODE_REFUSED;

/// What a call does to a palace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    /// Reads drawers, the graph or metadata.
    Read,
    /// Writes, deletes or changes them.
    Write,
}

/// A tm session binding, as tm answered it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    /// The session root's pid.
    pub root_pid: u32,
    /// The root's start time, microseconds since the Unix epoch.
    pub root_start_time_us: u64,
    /// The tm session id.
    pub session_id: String,
    /// The tm session kind.
    pub session_kind: String,
    /// The palace tm resolved at spawn.
    pub palace_id: String,
    /// Learned after the tm daemon's pid or start time changed.
    pub rebound: bool,
}

/// Why a caller is Unknown. Every variant is denied in enforce mode.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum UnknownReason {
    /// The kernel reported no peer, or the request arrived off the socket.
    #[error("no peer pid")]
    NoPeer,
    /// A hop's parent or start time could not be read.
    #[error("unreadable pid {pid}")]
    Unreadable {
        /// The hop.
        pid: u32,
    },
    /// A hop's start time changed during the walk, or postdates the accept.
    #[error("start time mismatch at pid {pid}")]
    StartTimeMismatch {
        /// The hop.
        pid: u32,
    },
    /// A hop started after the child below it.
    #[error("parent pid {pid} started after its child")]
    ParentStartedAfterChild {
        /// The parent hop.
        pid: u32,
    },
    /// The chain was longer than [`MAX_SCOPE_CHAIN`].
    #[error("ancestry over {MAX_SCOPE_CHAIN} hops")]
    ChainTooDeep,
    /// No tm root and no allowlisted executable on the chain.
    #[error("no tm session root")]
    NoRoot,
    /// An executable could not be read while looking for External.
    #[error("executable unreadable for pid {pid}")]
    ExeUnreadable {
        /// The hop.
        pid: u32,
    },
    /// An unbound chain with an allowlisted executable also has Claude Code
    /// on it, so it is not External (#14843).
    #[error("claude code on the chain at pid {pid}")]
    AgentOnChain {
        /// The agent hop.
        pid: u32,
    },
    /// Whether a hop is Claude Code could not be read (#14843).
    #[error("agent check unreadable for pid {pid}")]
    AgentUnreadable {
        /// The hop.
        pid: u32,
    },
    /// The tm lookup failed.
    #[error("{0}")]
    Tm(BindingError),
    /// tm named a root that is not on the chain, or an empty field.
    #[error("tm binding does not match the chain: {0}")]
    BindingMismatch(String),
}

/// Who the caller is, decided once per request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallerClass {
    /// A tm session root sits above the caller.
    Bound(Binding),
    /// An allowlisted executable with no tm root above it.
    External {
        /// The allowlisted process.
        root_pid: u32,
    },
    /// Everything else.
    Unknown(UnknownReason),
}

impl CallerClass {
    /// The audit spelling: `bound`, `external` or `unknown`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Bound(_) => "bound",
            Self::External { .. } => "external",
            Self::Unknown(_) => "unknown",
        }
    }
}

/// A resolved caller: its peer pid and class. Passed as a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerScope {
    /// The kernel-reported peer pid.
    pub peer_pid: Option<u32>,
    /// The class.
    pub class: CallerClass,
}

impl CallerScope {
    /// The tm root or allowlisted process, for the audit.
    pub fn root_pid(&self) -> Option<u32> {
        match &self.class {
            CallerClass::Bound(b) => Some(b.root_pid),
            CallerClass::External { root_pid } => Some(*root_pid),
            CallerClass::Unknown(_) => None,
        }
    }

    /// The bound palace, for the audit.
    pub fn bound_palace(&self) -> Option<&str> {
        match &self.class {
            CallerClass::Bound(b) => Some(&b.palace_id),
            _ => None,
        }
    }
}

/// What the audit records and the caller gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// In scope.
    Allow,
    /// Out of scope, allowed because the mode is report.
    WouldDeny,
    /// Out of scope and refused.
    Deny,
}

impl Verdict {
    /// The audit spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::WouldDeny => "would_deny",
            Self::Deny => "deny",
        }
    }
}

/// One scope decision, before the mode applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// In scope.
    pub allowed: bool,
    /// Why, for the audit.
    pub reason: String,
    /// The grant that allowed a foreign palace.
    pub grant_id: Option<String>,
}

impl Decision {
    pub(crate) fn allow(reason: impl Into<String>) -> Self {
        Self {
            allowed: true,
            reason: reason.into(),
            grant_id: None,
        }
    }

    pub(crate) fn deny(reason: impl Into<String>) -> Self {
        Self {
            allowed: false,
            reason: reason.into(),
            grant_id: None,
        }
    }
}

/// A call refused by project scope (enforce mode only).
///
/// Why: a foreign palace and a missing one must look the same to the caller,
/// or the refusal enumerates palaces.
/// What: with a palace, code [`CODE_SCOPE_PALACE`] (-32004) and the message
/// `palace not found: <palace as the caller named it>`, exactly the read
/// path's missing-palace answer. Without one, code [`CODE_SCOPE_REFUSED`]
/// (-32006) and `<method>: refused by project scope`.
/// Test: `foreign_and_missing_palace_refusals_are_identical`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ScopeDenied {
    /// A palace outside the caller's scope, or absent.
    #[error("palace not found: {requested}")]
    Palace {
        /// The palace as the caller named it.
        requested: String,
    },
    /// A call that names no palace.
    #[error("{method}: refused by project scope")]
    Method {
        /// The wire method.
        method: String,
    },
}

impl ScopeDenied {
    /// The JSON-RPC code.
    pub fn code(&self) -> i64 {
        match self {
            Self::Palace { .. } => CODE_SCOPE_PALACE,
            Self::Method { .. } => CODE_SCOPE_REFUSED,
        }
    }

    /// The wire error.
    pub fn to_rpc_error(&self) -> trusty_common::uds::server::RpcError {
        trusty_common::uds::server::RpcError::new(self.code(), self.to_string())
    }
}
