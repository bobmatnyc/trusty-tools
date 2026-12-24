//! Linux: the client socket's owner uid from `/proc/net/tcp{,6}` (#13963).
//!
//! Why: both tables are world-readable and column 8 is each socket's owner
//! uid (proc(5)), root's sockets included. The secrets bridge already
//! parses these rows (`pid_map::linux::parse_row`), so this reuses it.
//! What: [`uid_in_tables`] is the pure scan, compiled into tests on every
//! OS; [`uid_of_client`] reads both tables and calls it. A row with inode 0
//! (a socket no process holds, such as one in `TIME_WAIT`, which prints
//! uid 0) never matches. Either table unreadable is `None` (fail closed).
//! Test: `linux_fixture_picks_the_client_row_not_the_server_row`.

// #13963: off Linux only the pure scan is exercised, by tests.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::net::SocketAddr;

use super::{agree, same_endpoint};
use crate::secrets_uds::pid_map::linux::{Row, parse_row};

/// The owner uid of the client socket `peer` -> `local` in the table texts
/// `tables`, each with its header line.
///
/// What: the rows whose local end is `peer`, whose remote end is `local` and
/// whose inode is non-zero must all carry one uid; see [`agree`].
/// Test: `linux_fixture_picks_the_client_row_not_the_server_row`.
pub(super) fn uid_in_tables<'a>(
    tables: impl IntoIterator<Item = &'a str>,
    local: SocketAddr,
    peer: SocketAddr,
) -> Option<u32> {
    let rows = tables
        .into_iter()
        .flat_map(|text| text.lines().skip(1).filter_map(parse_row));
    agree(rows.filter_map(|row| {
        let Row {
            local: near,
            remote: far,
            uid,
            inode,
        } = row;
        // #13963: inode 0 is a socket no process holds (TIME_WAIT prints uid 0).
        let live = inode != 0;
        (live && same_endpoint(near, peer) && same_endpoint(far, local)).then_some(uid)
    }))
}

/// Both of this host's tables, scanned with [`uid_in_tables`].
///
/// Test: `a_real_loopback_client_resolves_to_this_euid`.
#[cfg(target_os = "linux")]
pub(super) fn uid_of_client(local: SocketAddr, peer: SocketAddr) -> Option<u32> {
    let v4 = std::fs::read_to_string("/proc/net/tcp").ok()?;
    let v6 = std::fs::read_to_string("/proc/net/tcp6").ok()?;
    uid_in_tables([v4.as_str(), v6.as_str()], local, peer)
}
