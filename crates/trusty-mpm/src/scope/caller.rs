//! Which session a socket caller belongs to, from its kernel peer and its
//! process ancestry (#14699).
//!
//! Why: `scope.grant_issue` must know who issues, and nothing the caller
//! sends may say so. The kernel reports the peer pid; tm walks up the
//! process table from it to the nearest registered session root.
//! What: [`caller_binding`] refuses a missing peer, a pid that started after
//! the request was accepted (reuse), any unreadable hop, a chain longer than
//! [`MAX_WALK`], and a walk that reaches pid 0 or 1 or a self-parented pid
//! without a root. A hop matches only on its exact `(pid, start time)`, so a
//! dead root's reused pid never matches. The walk reads only `parent` and
//! `start_time`, which macOS answers across uids.
//! Test: `scope::tests` (`caller_*`).

use trusty_secrets::ancestry::ProcessTable;

use super::grant::Refusal;
use super::registry::{Binding, Root, ScopeRegistry};

/// The longest ancestry walk; a deeper chain is refused.
pub const MAX_WALK: usize = 64;

/// The kernel peer of one socket request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Peer {
    /// The pid the kernel reported, and the accept instant in Unix seconds.
    Kernel {
        /// The peer pid.
        pid: u32,
        /// When the connection was accepted, Unix seconds.
        seen_at: u64,
    },
    /// No kernel pid; the text says why.
    Missing(String),
}

impl Peer {
    /// The peer of the socket dispatch now running.
    pub fn from_socket(peer: Option<trusty_common::uds::server::RequestPeer>) -> Self {
        match peer {
            Some(p) => Self::Kernel {
                pid: p.pid,
                seen_at: p
                    .accepted_at
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs()),
            },
            None => Self::Missing(
                "the daemon socket could not read the calling process's pid".to_owned(),
            ),
        }
    }
}

/// The binding of the session `peer` belongs to.
///
/// # Errors
///
/// [`Refusal::NoPeer`] for a missing peer; [`Refusal::CallerUnbound`] for a
/// reused pid, an unreadable hop, a walk past [`MAX_WALK`], or no root.
///
/// Test: `caller_under_a_registered_root_is_that_session`,
/// `caller_with_no_peer_is_refused`, `caller_with_a_reused_pid_is_refused`,
/// `caller_with_an_unreadable_hop_is_refused`,
/// `caller_reaching_launchd_is_unbound`, `caller_chain_past_the_cap_is_refused`.
pub fn caller_binding(
    registry: &ScopeRegistry,
    table: &dyn ProcessTable,
    peer: &Peer,
) -> Result<Binding, Refusal> {
    let (pid, seen_at) = match peer {
        Peer::Kernel { pid, seen_at } => (*pid, *seen_at),
        Peer::Missing(why) => return Err(Refusal::NoPeer(why.clone())),
    };
    let unbound = |why: String| Refusal::CallerUnbound(why);
    let started = table
        .start_unix_secs(pid)
        .map_err(|e| unbound(format!("peer pid {pid}: {e}")))?;
    if started > seen_at {
        return Err(unbound(format!(
            "pid {pid} now names a process started after the request arrived"
        )));
    }
    let mut current = pid;
    for _ in 0..MAX_WALK {
        let start = table
            .start_time(current)
            .map_err(|e| unbound(format!("pid {current}: {e}")))?;
        if let Some(binding) = registry.binding_for_root(Root {
            pid: current,
            start,
        }) {
            return Ok(binding);
        }
        let parent = table
            .parent(current)
            .map_err(|e| unbound(format!("pid {current}: {e}")))?;
        if parent <= 1 || parent == current {
            return Err(unbound(format!(
                "no tm session root above pid {pid} (reached pid {parent})"
            )));
        }
        current = parent;
    }
    Err(unbound(format!(
        "no tm session root within {MAX_WALK} ancestors of pid {pid}"
    )))
}
