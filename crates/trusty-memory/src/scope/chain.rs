//! The caller's process ancestry, as (pid, start time) per hop (#14699).
//!
//! Why: a pid names a process only while it lives, so each hop is named by its
//! pid and its start time, and a hop that cannot be read proves nothing.
//! What: [`walk`] from the kernel-reported peer pid up to (not including)
//! pid 1, over trusty-secrets' [`ProcessTable`]. Any read error, a start time
//! that changes during the read, a parent that started after its child, a
//! self-parented pid or a chain longer than [`MAX_SCOPE_CHAIN`] is an
//! [`UnknownReason`]; the caller then classifies the peer Unknown.
//! Test: `scope::tests` (`fail_open_*`).

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use trusty_secrets::ancestry::ProcessTable;

use super::UnknownReason;

/// The longest ancestry the walk follows before it gives up.
///
/// Why: a real chain is about 6 to 12 hops (shim, agent, shell, pane, tmux);
/// 64 leaves room for nesting and still bounds a loop.
pub const MAX_SCOPE_CHAIN: usize = 64;

/// How far a peer's start may read past the accept instant (#14699).
///
/// Why: Linux derives the start from `btime`, which is whole seconds, so a
/// process that started and connected within one second can read as later.
const ACCEPT_SLACK_US: u64 = 1_000_000;

/// One hop of a caller's ancestry: a pid and its start time.
///
/// Why: the wire unit tm's `scope.binding_lookup` reads.
/// What: `start_time_us` is microseconds since the Unix epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ChainLink {
    /// The process id.
    pub pid: u32,
    /// Its start time, microseconds since the Unix epoch.
    pub start_time_us: u64,
}

/// Walk from `peer` to the hop below pid 1, nearest first.
///
/// Why: see the module docs; every failure is Unknown, never "no root".
/// What: for each pid above 1 reads the start time, then the parent, then
/// the start time again. A changed start time is a pid reused mid-read, and a
/// parent whose start is later than its child's is a reused parent pid. When
/// `accepted_at` is given, the peer itself must have started before it.
/// Test: `fail_open_unreadable_pid_is_unknown`,
/// `fail_open_start_time_mismatch_is_unknown`,
/// `fail_open_parent_started_after_child_is_unknown`,
/// `fail_open_chain_over_the_depth_cap_is_unknown`.
pub(crate) fn walk(
    procs: &dyn ProcessTable,
    peer: u32,
    accepted_at: Option<SystemTime>,
) -> Result<Vec<ChainLink>, UnknownReason> {
    let mut chain: Vec<ChainLink> = Vec::new();
    let mut pid = peer;
    while pid > 1 {
        if chain.len() >= MAX_SCOPE_CHAIN {
            return Err(UnknownReason::ChainTooDeep);
        }
        let unreadable = |_| UnknownReason::Unreadable { pid };
        let start = procs.start_unix_micros(pid).map_err(unreadable)?;
        let parent = procs.parent(pid).map_err(unreadable)?;
        let again = procs.start_unix_micros(pid).map_err(unreadable)?;
        if again != start {
            return Err(UnknownReason::StartTimeMismatch { pid });
        }
        if let Some(child) = chain.last()
            && start > child.start_time_us
        {
            return Err(UnknownReason::ParentStartedAfterChild { pid });
        }
        if parent == pid {
            return Err(UnknownReason::Unreadable { pid });
        }
        chain.push(ChainLink {
            pid,
            start_time_us: start,
        });
        pid = parent;
    }
    let Some(first) = chain.first() else {
        return Err(UnknownReason::NoPeer);
    };
    if let Some(accepted) = accepted_at.and_then(micros_since_epoch)
        && first.start_time_us > accepted.saturating_add(ACCEPT_SLACK_US)
    {
        return Err(UnknownReason::StartTimeMismatch { pid: first.pid });
    }
    Ok(chain)
}

/// `at` in microseconds since the Unix epoch; `None` before it.
fn micros_since_epoch(at: SystemTime) -> Option<u64> {
    let since = at.duration_since(UNIX_EPOCH).ok()?;
    u64::try_from(since.as_micros()).ok()
}
