//! The presence routes' peer-uid check (#13963 slice 2).
//!
//! Why: the loopback listener's headers (`Host`, `Origin`, the tailnet login
//! header that `tailscale serve` sets) can be forged by any local process
//! that dials the raw socket, another user's included. Such a process could
//! read `pending` or reset the owner's open challenge with repeated
//! `approve`. The kernel's socket table names the owner uid of the client's
//! socket without privilege, root's included, so the console asks it. A pid
//! lookup cannot do this: another user's or root's process is invisible to
//! it.
//! What: [`peer_uid`] takes the connection's two ends from the accept-time
//! connect info (`PeerLookup::ends`) and reads the client socket's owner uid
//! with a [`UidOf`] reader ([`uid_of_client`] in production) on the blocking
//! pool, under [`VERDICT_BOUND`], once per request. [`decide`] admits this
//! process's effective uid or root: `tailscale serve` hands the request over
//! from tailscaled, which runs as root (the Linux default, the standalone
//! macOS network extension). No connect info, no ends, no matching socket,
//! two matching sockets with different uids, or an expired bound all read as
//! [`PeerUid::Unreadable`] (fail closed).
//!
//! Limit: a tailscaled under its own non-root uid is refused. Admitting it
//! needs a `[presence] serve_uid` setting, an open question on #13963.
//! Test: `tests.rs` beside this module; the guard cases in
//! `presence_uds/tests.rs`.

#[cfg(any(target_os = "linux", test))]
mod linux;
#[cfg(any(target_os = "macos", test))]
mod macos;
#[cfg(test)]
mod tests;

use std::net::SocketAddr;

use axum::extract::ConnectInfo;
use axum::http::Extensions;

use crate::secrets_uds::verdict::{PeerLookup, VERDICT_BOUND};

/// Reads the owner uid of the client socket `peer` connected to the
/// console's `local`; `None` when it cannot be found.
pub type UidOf = fn(local: SocketAddr, peer: SocketAddr) -> Option<u32>;

/// What the peer-uid step found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerUid {
    /// The client socket belongs to this user or root.
    Admitted,
    /// The client socket belongs to this other uid.
    Foreign(u32),
    /// No ends, no single owner, or no answer in time.
    Unreadable,
}

/// The decision for a client socket owned by `uid`, for a console running
/// as `euid`.
///
/// What: `euid` or 0 is [`PeerUid::Admitted`]; any other uid is
/// [`PeerUid::Foreign`]; `None` is [`PeerUid::Unreadable`].
/// Test: `the_uid_decision_admits_only_this_uid_or_root`.
pub fn decide(uid: Option<u32>, euid: u32) -> PeerUid {
    match uid {
        // #13963: root is tailscaled, the client behind `tailscale serve`.
        Some(uid) if uid == euid || uid == 0 => PeerUid::Admitted,
        Some(uid) => PeerUid::Foreign(uid),
        None => PeerUid::Unreadable,
    }
}

/// The peer-uid step for the connection in `extensions`.
///
/// What: see the module docs. The guard runs it before any header check.
/// Test: `an_unreadable_peer_is_refused`,
/// `a_foreign_uid_peer_with_valid_serve_headers_is_refused`.
pub async fn peer_uid(extensions: &Extensions, uid_of: UidOf) -> PeerUid {
    let ends = extensions
        .get::<ConnectInfo<PeerLookup>>()
        .and_then(|ConnectInfo(lookup)| lookup.ends());
    let Some((local, peer)) = ends else {
        return PeerUid::Unreadable;
    };
    let read = tokio::task::spawn_blocking(move || uid_of(local, peer));
    match tokio::time::timeout(VERDICT_BOUND, read).await {
        Ok(Ok(uid)) => decide(uid, own_euid()),
        _ => PeerUid::Unreadable,
    }
}

/// This process's effective uid.
pub fn own_euid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// The owner uid of the client socket `peer` connected to the console's
/// `local`: the socket whose local end is `peer` and whose remote end is
/// `local`, never the console's own accepted socket.
///
/// What: Linux scans `/proc/net/tcp` and `/proc/net/tcp6`
/// (`linux::uid_of_client`); macOS reads `net.inet.tcp.pcblist64`
/// (`macos::uid_of_client`); any other target answers `None`, so every
/// client is refused. Blocking I/O; call it off the async threads.
/// Test: `a_real_loopback_client_resolves_to_this_euid`,
/// `a_real_root_owned_peer_is_seen_as_root`.
#[cfg(target_os = "linux")]
pub fn uid_of_client(local: SocketAddr, peer: SocketAddr) -> Option<u32> {
    linux::uid_of_client(local, peer)
}

/// The owner uid of the client socket `peer` -> `local` (macOS).
///
/// Test: `a_real_loopback_client_resolves_to_this_euid`.
#[cfg(target_os = "macos")]
pub fn uid_of_client(local: SocketAddr, peer: SocketAddr) -> Option<u32> {
    macos::uid_of_client(local, peer)
}

// #13963: no socket table to read, so every client is refused.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn uid_of_client(_local: SocketAddr, _peer: SocketAddr) -> Option<u32> {
    None
}

// #13963: only the Linux and macOS readers compare endpoints.
#[cfg_attr(
    not(any(target_os = "linux", target_os = "macos", test)),
    allow(dead_code)
)]
/// Whether `a` and `b` are the same endpoint, an IPv4-mapped IPv6 address
/// equal to its IPv4 form.
fn same_endpoint(a: SocketAddr, b: SocketAddr) -> bool {
    a.port() == b.port() && a.ip().to_canonical() == b.ip().to_canonical()
}

#[cfg_attr(
    not(any(target_os = "linux", target_os = "macos", test)),
    allow(dead_code)
)]
/// The one uid every matching socket carries; `None` for no match or for
/// two matches with different uids (#13963: ambiguity fails closed).
///
/// Test: `linux_fixture_picks_the_client_row_not_the_server_row`.
fn agree(mut uids: impl Iterator<Item = u32>) -> Option<u32> {
    let first = uids.next()?;
    uids.all(|uid| uid == first).then_some(first)
}
