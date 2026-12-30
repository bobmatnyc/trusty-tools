//! macOS: the client socket's owner uid from `net.inet.tcp.pcblist64`
//! (#13963 slice 2).
//!
//! Why: the per-pid libproc calls cannot see root's tailscaled. The
//! `pcblist64` sysctl (XNU `tcp_pcblist64`) lists every TCP socket with no
//! privilege filter, one self-contained `struct xtcpcb64` record per socket,
//! and each record embeds the socket's `so_uid` (`kauth_cred_getuid` of its
//! creation credential). The struct is in the public SDK (`pack(4)`), so its
//! offsets are known; see the spec on #13963.
//! What: [`pcblist`] reads the sysctl (macOS only); [`records`] walks the
//! buffer, an `xinpgen` header, `xt_len`-sized records and a trailing
//! `xinpgen`; [`uid_in`] finds the client socket's record. Fields are read
//! at named byte offsets with `from_ne_bytes`/`from_be_bytes` over bounds-
//! checked slices, never through a struct mirror. Only the `sysctlbyname`
//! calls are `unsafe`. Every check fails closed: a header or trailer of the
//! wrong length, a record whose `xt_len` is not [`XT_LEN`] or that runs past
//! the buffer, and bytes after the trailer make the whole table unreadable;
//! a record that is not TCP over IPv4 or IPv6 never matches. The parser is
//! pure over `&[u8]`, so Linux tests run it on a captured macOS buffer.
//! Test: `macos_fixture_picks_the_client_record`,
//! `a_malformed_pcblist64_table_reads_as_nothing`,
//! `pcblist64_offsets_match_the_sdk`.

// #13963: off macOS only the pure parser is exercised, by tests.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use super::{agree, same_endpoint};

/// `sizeof(struct xinpgen)`: the header and the trailer.
pub(super) const XINPGEN_LEN: usize = 24;
/// `sizeof(struct xtcpcb64)`: every record's `xt_len`.
pub(super) const XT_LEN: usize = 472;

// Offsets inside the SDK structs, from clang `offsetof` against the macOS
// 26.6.2 arm64 SDK (#13963 spec, E1).
/// `xtcpcb64.xt_inpcb`.
pub(super) const XT_INPCB: usize = 4;
/// `xinpcb64.inp_fport`, `inp_lport`, `inp_vflag`, `inp_dependfaddr`,
/// `inp_dependladdr`, `xi_socket`.
pub(super) const XI_FPORT: usize = 16;
pub(super) const XI_LPORT: usize = 18;
pub(super) const XI_VFLAG: usize = 92;
pub(super) const XI_FADDR: usize = 96;
pub(super) const XI_LADDR: usize = 112;
pub(super) const XI_SOCKET: usize = 144;
/// `xsocket64.xso_protocol`, `so_uid`.
pub(super) const SO_PROTOCOL: usize = 28;
pub(super) const SO_UID: usize = 104;

/// The same fields as offsets into one `xtcpcb64` record.
pub(super) const OFF_FPORT: usize = XT_INPCB + XI_FPORT;
pub(super) const OFF_LPORT: usize = XT_INPCB + XI_LPORT;
pub(super) const OFF_VFLAG: usize = XT_INPCB + XI_VFLAG;
pub(super) const OFF_FADDR: usize = XT_INPCB + XI_FADDR;
pub(super) const OFF_LADDR: usize = XT_INPCB + XI_LADDR;
pub(super) const OFF_PROTOCOL: usize = XT_INPCB + XI_SOCKET + SO_PROTOCOL;
pub(super) const OFF_SO_UID: usize = XT_INPCB + XI_SOCKET + SO_UID;

// #13963 (Architect Q3): the layout is pinned here; an SDK change fails the
// build or the real lookup test, never opens the check.
const _: () = assert!(XINPGEN_LEN == 24);
const _: () = assert!(XT_LEN == 472);
const _: () = assert!(OFF_FPORT == 20 && OFF_LPORT == 22);
const _: () = assert!(OFF_VFLAG == 96 && OFF_FADDR == 100 && OFF_LADDR == 116);
const _: () = assert!(OFF_PROTOCOL == 176);
const _: () = assert!(OFF_SO_UID == 252);
const _: () = assert!(OFF_SO_UID + 4 <= XT_LEN);

/// `INP_IPV4`, `INP_IPV6` (`<netinet/in_pcb.h>`).
const INP_IPV4: u8 = 0x1;
const INP_IPV6: u8 = 0x2;
/// `IPPROTO_TCP`.
const PROTO_TCP: u32 = 6;
/// How many times [`pcblist`] retries a table that grew between calls.
const ATTEMPTS: usize = 3;

/// The `N` bytes at `off` in `buf`, when they fit.
fn bytes<const N: usize>(buf: &[u8], off: usize) -> Option<[u8; N]> {
    buf.get(off..off.checked_add(N)?)?.try_into().ok()
}

/// The native-endian `u32` at `off` in `buf`, when it fits.
fn word(buf: &[u8], off: usize) -> Option<u32> {
    bytes::<4>(buf, off).map(u32::from_ne_bytes)
}

/// The records of the table `buf`; `None` when the table is malformed.
///
/// What: the header's length must be [`XINPGEN_LEN`]; each record's
/// `xt_len` must be [`XT_LEN`] and fit the buffer; the walk ends at a
/// trailer of [`XINPGEN_LEN`] that ends the buffer exactly.
/// Test: `a_malformed_pcblist64_table_reads_as_nothing`.
pub(super) fn records(buf: &[u8]) -> Option<Vec<&[u8]>> {
    if usize::try_from(word(buf, 0)?).ok()? != XINPGEN_LEN {
        return None;
    }
    let mut off = XINPGEN_LEN;
    let mut out = Vec::new();
    loop {
        let len = usize::try_from(word(buf, off)?).ok()?;
        let end = off.checked_add(len)?;
        if len == XINPGEN_LEN {
            return (end == buf.len()).then_some(out);
        }
        if len != XT_LEN {
            return None;
        }
        out.push(buf.get(off..end)?);
        off = end;
    }
}

/// The endpoint in `rec` whose address is at `addr_off` and port at
/// `port_off`; `None` when `vflag` names neither family.
fn endpoint(rec: &[u8], addr_off: usize, port_off: usize, vflag: u8) -> Option<SocketAddr> {
    let addr = bytes::<16>(rec, addr_off)?;
    // Ports are in network byte order.
    let port = u16::from_be_bytes(bytes::<2>(rec, port_off)?);
    let ip = if vflag & INP_IPV6 != 0 {
        IpAddr::V6(Ipv6Addr::from(addr))
    } else if vflag & INP_IPV4 != 0 {
        // `in_addr_4in6`: the IPv4 address is the last word.
        IpAddr::V4(Ipv4Addr::new(addr[12], addr[13], addr[14], addr[15]))
    } else {
        return None;
    };
    Some(SocketAddr::new(ip, port))
}

/// One record's local end, remote end and owner uid; `None` when it is not
/// TCP over IPv4 or IPv6.
pub(super) fn parse(rec: &[u8]) -> Option<(SocketAddr, SocketAddr, u32)> {
    if word(rec, OFF_PROTOCOL)? != PROTO_TCP {
        return None;
    }
    let vflag = *rec.get(OFF_VFLAG)?;
    let local = endpoint(rec, OFF_LADDR, OFF_LPORT, vflag)?;
    let remote = endpoint(rec, OFF_FADDR, OFF_FPORT, vflag)?;
    Some((local, remote, word(rec, OFF_SO_UID)?))
}

/// The owner uid of the client socket `peer` -> `local` in the table `buf`.
///
/// What: the records whose local end is `peer` and whose remote end is
/// `local` must all carry one uid; see [`agree`]. A malformed table is
/// `None`.
/// Test: `macos_fixture_picks_the_client_record`.
pub(super) fn uid_in(buf: &[u8], local: SocketAddr, peer: SocketAddr) -> Option<u32> {
    let records = records(buf)?;
    agree(
        records
            .into_iter()
            .filter_map(parse)
            .filter_map(|(l, r, uid)| {
                (same_endpoint(l, peer) && same_endpoint(r, local)).then_some(uid)
            }),
    )
}

/// This host's table, scanned with [`uid_in`].
///
/// Test: `a_real_loopback_client_resolves_to_this_euid`.
#[cfg(target_os = "macos")]
pub(super) fn uid_of_client(local: SocketAddr, peer: SocketAddr) -> Option<u32> {
    uid_in(&pcblist()?, local, peer)
}

/// The whole `net.inet.tcp.pcblist64` table, or `None` when unreadable.
///
/// What: sizes the table, reads it into a buffer with slack, and retries up
/// to [`ATTEMPTS`] times when it grew past the slack.
/// Test: `a_real_loopback_client_resolves_to_this_euid`.
#[cfg(target_os = "macos")]
pub(super) fn pcblist() -> Option<Vec<u8>> {
    let name = c"net.inet.tcp.pcblist64";
    for _ in 0..ATTEMPTS {
        let mut need: libc::size_t = 0;
        // SAFETY: a size query: no output buffer, `need` is a valid size_t.
        let rc = unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                std::ptr::null_mut(),
                &mut need,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 || need == 0 {
            return None;
        }
        let cap = need.checked_add(need / 2)?.checked_add(4096)?;
        let mut buf = vec![0u8; cap];
        let mut got = cap;
        // SAFETY: `buf` is writable for `got` bytes; the kernel writes at most
        // `got` bytes and stores the count back into `got`.
        let rc = unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                buf.as_mut_ptr().cast(),
                &mut got,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc == 0 && got <= cap {
            buf.truncate(got);
            return Some(buf);
        }
    }
    None
}
