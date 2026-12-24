//! The peer-uid resolver: real lookups, Linux and macOS fixtures (#13963).
//!
//! Why: the resolver must name the CLIENT socket's owner, not the console's
//! own accepted socket. A real loopback test cannot tell the two apart (both
//! ends belong to the test), so the fixtures carry the two ends of one
//! connection under different uids, and the ignored real-root test connects
//! to another uid's listener.
//! What: synthetic `/proc/net/tcp{,6}` rows; a `pcblist64` buffer captured on
//! macOS 26.6.2 arm64 with its expected uids (`testdata/`); the real table
//! on this host; the SDK offsets.

use std::net::{SocketAddr, TcpListener, TcpStream};

use serde_json::Value;

use super::macos::{self, OFF_FPORT, OFF_LADDR, OFF_LPORT, OFF_PROTOCOL, OFF_SO_UID, OFF_VFLAG};
use super::{linux, own_euid, uid_of_client};

const TCP: &str = include_str!("testdata/proc_net_tcp.txt");
const TCP6: &str = include_str!("testdata/proc_net_tcp6.txt");
const PCBLIST64: &[u8] = include_bytes!("testdata/pcblist64-arm64.bin");
const PCBLIST64_JSON: &str = include_str!("testdata/pcblist64-arm64.json");

fn addr(text: &str) -> SocketAddr {
    text.parse().expect("socket address")
}

/// [`linux::uid_in_tables`] over both fixture tables, for the client
/// `peer` of the console's `local`.
fn linux_uid(local: &str, peer: &str) -> Option<u32> {
    linux::uid_in_tables([TCP, TCP6], addr(local), addr(peer))
}

/// b1: one connection's two rows carry different uids (server 1000, client
/// 0); the resolver names the client's. A `TIME_WAIT` row (inode 0, uid 0)
/// never matches, on its own or beside a live row; two live client rows
/// with different uids are ambiguous; IPv6 and an IPv4 client of a
/// dual-stack listener resolve across the two tables.
#[test]
fn linux_fixture_picks_the_client_row_not_the_server_row() {
    let console = "127.0.0.1:7788";
    assert_eq!(linux_uid(console, "127.0.0.1:50000"), Some(0), "client row");
    // The swapped query is the console's own socket: a resolver matching the
    // wrong end answers this uid instead.
    assert_eq!(
        linux_uid("127.0.0.1:50000", console),
        Some(1000),
        "server row"
    );
    assert_eq!(
        linux_uid(console, "127.0.0.1:50001"),
        None,
        "only TIME_WAIT"
    );
    assert_eq!(linux_uid(console, "127.0.0.1:50002"), None, "ambiguous");
    assert_eq!(linux_uid("[::1]:7788", "[::1]:50003"), Some(0), "ipv6");
    assert_eq!(
        linux_uid("[::ffff:127.0.0.1]:7788", "[::ffff:127.0.0.1]:50004"),
        Some(0),
        "ipv4-mapped"
    );
    assert_eq!(linux_uid(console, "127.0.0.1:1"), None, "no row");
}

/// One expected pair from the `.json` beside the captured buffer.
struct Pair {
    server: SocketAddr,
    client: SocketAddr,
    server_uid: u32,
    client_uid: u32,
}

fn pairs() -> Vec<Pair> {
    let meta: Value = serde_json::from_str(PCBLIST64_JSON).expect("fixture json");
    let uid = |v: &Value| u32::try_from(v.as_u64().expect("uid")).expect("u32 uid");
    meta["pairs"]
        .as_array()
        .expect("pairs")
        .iter()
        .map(|p| Pair {
            server: addr(p["server"].as_str().expect("server")),
            client: addr(p["client"].as_str().expect("client")),
            server_uid: uid(&p["server_uid"]),
            client_uid: uid(&p["client_uid"]),
        })
        .collect()
}

/// b2: on real kernel bytes, each pair's client query names the client's
/// uid and the swapped query the server's; the Tailscale pair's two ends
/// differ (root server, user client), so a swapped match fails.
#[test]
fn macos_fixture_picks_the_client_record() {
    let meta: Value = serde_json::from_str(PCBLIST64_JSON).expect("fixture json");
    let records = macos::records(PCBLIST64).expect("well-formed fixture");
    assert_eq!(Some(records.len() as u64), meta["kept_records"].as_u64());
    let pairs = pairs();
    assert!(
        pairs.iter().any(|p| p.server_uid != p.client_uid),
        "the fixture needs a pair with two uids"
    );
    for p in &pairs {
        let (server, client) = (p.server, p.client);
        assert_eq!(
            macos::uid_in(PCBLIST64, server, client),
            Some(p.client_uid),
            "client of {server}"
        );
        assert_eq!(
            macos::uid_in(PCBLIST64, client, server),
            Some(p.server_uid),
            "server end of {client}"
        );
    }
    let nobody = addr("127.0.0.1:1");
    assert_eq!(macos::uid_in(PCBLIST64, pairs[0].server, nobody), None);
}

/// The byte offset of the fixture record whose local end is `local` and
/// remote end is `remote`.
fn record_offset(local: SocketAddr, remote: SocketAddr) -> usize {
    let records = macos::records(PCBLIST64).expect("well-formed fixture");
    let index = records
        .iter()
        .position(|rec| macos::parse(rec).is_some_and(|(l, r, _)| l == local && r == remote))
        .expect("record in fixture");
    macos::XINPGEN_LEN + index * macos::XT_LEN
}

/// Overwrite the native-endian `u32` at `off` in `buf` with `value`.
fn set_word(buf: &mut [u8], off: usize, value: u32) {
    buf[off..off + 4].copy_from_slice(&value.to_ne_bytes());
}

/// The fixture with the `u32` at `off` set to `value`.
fn with_word(off: usize, value: u32) -> Vec<u8> {
    let mut buf = PCBLIST64.to_vec();
    set_word(&mut buf, off, value);
    buf
}

/// The fixture with the byte at `off` set to `value`.
fn with_byte(off: usize, value: u8) -> Vec<u8> {
    let mut buf = PCBLIST64.to_vec();
    buf[off] = value;
    buf
}

/// The failure-mode table: a malformed table, a record of another family or
/// protocol, and two matching records with different uids all read as no
/// uid (fail closed).
#[test]
fn a_malformed_pcblist64_table_reads_as_nothing() {
    let pairs = pairs();
    let tailscale = &pairs[0];
    let (server, client) = (tailscale.server, tailscale.client);
    let lookup = |buf: &[u8]| macos::uid_in(buf, server, client);
    assert_eq!(lookup(PCBLIST64), Some(tailscale.client_uid), "baseline");
    let at = record_offset(client, server);
    let trailer = PCBLIST64.len() - macos::XINPGEN_LEN;
    let mut extra = PCBLIST64.to_vec();
    extra.push(0);
    let mut twin = PCBLIST64[at..at + macos::XT_LEN].to_vec();
    set_word(&mut twin, OFF_SO_UID, 4242);
    let mut ambiguous = PCBLIST64[..trailer].to_vec();
    ambiguous.extend_from_slice(&twin);
    ambiguous.extend_from_slice(&PCBLIST64[trailer..]);
    let cases = [
        ("truncated", PCBLIST64[..PCBLIST64.len() - 1].to_vec()),
        ("bytes after the trailer", extra),
        ("header length", with_word(0, 0)),
        ("xt_len 260", with_word(macos::XINPGEN_LEN, 260)),
        ("xt_len past the buffer", with_word(at, 1 << 20)),
        ("unknown vflag", with_byte(at + OFF_VFLAG, 0)),
        ("not tcp", with_word(at + OFF_PROTOCOL, 17)),
        ("two uids", ambiguous),
    ];
    for (case, buf) in cases {
        assert_eq!(lookup(&buf), None, "{case}");
    }
}

/// The clang `offsetof` output against the macOS 26.6.2 arm64 SDK, as
/// recorded in the #13963 spec (E1); `pack(4)` structs.
const SDK_PROBE: &str = "\
sizeof xsocket64=108 off so_uid=104 so_pcb=20 xso_family=32 xso_protocol=28
sizeof xinpcb64=260 off xi_inpp=8 fport=16 lport=18 vflag=92 faddr=96 laddr=112 xi_socket=144
sizeof xtcpcb64=472 off xt_inpcb=4 sizeof xinpgen=24";

/// The number after `key=` in [`SDK_PROBE`].
fn probe(key: &str) -> usize {
    let needle = format!("{key}=");
    SDK_PROBE
        .split_whitespace()
        .find_map(|word| word.strip_prefix(needle.as_str()))
        .unwrap_or_else(|| panic!("{key} not in the probe"))
        .parse()
        .expect("number")
}

/// c: every offset the parser reads is the SDK's, composed through the
/// embedded structs; the fixture's records all carry the SDK's `xt_len`.
#[test]
fn pcblist64_offsets_match_the_sdk() {
    let inpcb = probe("xt_inpcb");
    let socket = inpcb + probe("xi_socket");
    assert_eq!(macos::XT_LEN, probe("xtcpcb64"));
    assert_eq!(macos::XINPGEN_LEN, probe("xinpgen"));
    assert_eq!(OFF_FPORT, inpcb + probe("fport"));
    assert_eq!(OFF_LPORT, inpcb + probe("lport"));
    assert_eq!(OFF_VFLAG, inpcb + probe("vflag"));
    assert_eq!(macos::OFF_FADDR, inpcb + probe("faddr"));
    assert_eq!(OFF_LADDR, inpcb + probe("laddr"));
    assert_eq!(OFF_PROTOCOL, socket + probe("xso_protocol"));
    assert_eq!(OFF_SO_UID, socket + probe("so_uid"));
    assert!(OFF_SO_UID + 4 <= probe("xtcpcb64"));
    for rec in macos::records(PCBLIST64).expect("well-formed fixture") {
        assert_eq!(rec.len(), probe("xtcpcb64"));
    }
}

/// a: the real table on this host. A loopback listener accepts a connection
/// from this process on IPv4 and IPv6; the client socket names this euid,
/// and a client port nothing holds names nobody.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_real_loopback_client_resolves_to_this_euid() {
    for bind in ["127.0.0.1:0", "[::1]:0"] {
        let listener = TcpListener::bind(bind).expect("bind");
        let client = TcpStream::connect(listener.local_addr().expect("addr")).expect("connect");
        let (accepted, peer) = listener.accept().expect("accept");
        let local = accepted.local_addr().expect("local addr");
        assert_eq!(peer, client.local_addr().expect("client addr"));
        assert_eq!(
            uid_of_client(local, peer),
            Some(own_euid()),
            "the client socket {peer} -> {local}"
        );
        let nobody = SocketAddr::new(local.ip(), 1);
        assert_eq!(uid_of_client(local, nobody), None, "{bind}");
        drop((client, accepted));
    }
}

/// The listener [`a_real_root_owned_peer_is_seen_as_root`] dials: the env
/// var, else systemd-resolved's TCP stub on Linux.
fn root_listener() -> SocketAddr {
    match std::env::var("TRUSTY_PRESENCE_ROOT_LISTENER") {
        Ok(text) => addr(&text),
        Err(_) if cfg!(target_os = "linux") => addr("127.0.0.53:53"),
        Err(_) => panic!("set TRUSTY_PRESENCE_ROOT_LISTENER=<ip:port> of a root listener"),
    }
}

/// Whether host uid `uid` is mapped into the namespace whose `uid_map` text
/// this is: some `inside outside count` line has `outside <= uid <
/// outside + count`. An empty map maps nothing.
fn uid_is_mapped(uid_map: &str, uid: u32) -> bool {
    uid_map.lines().any(|line| {
        let mut fields = line.split_whitespace().map(str::parse::<u64>);
        match (fields.next(), fields.next(), fields.next()) {
            (Some(Ok(_inside)), Some(Ok(outside)), Some(Ok(count))) => {
                (outside..outside + count).contains(&u64::from(uid))
            }
            _ => false,
        }
    })
}

/// The uid the kernel prints for an unmapped owner:
/// `/proc/sys/kernel/overflowuid`, else 65534.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn overflow_uid() -> u32 {
    std::fs::read_to_string("/proc/sys/kernel/overflowuid")
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(65_534)
}

/// The uid the server end must read as: `expected` when this process's user
/// namespace maps it (or has no `/proc/self/uid_map`, as on macOS), else the
/// kernel overflow uid, which the resolver must report as-is (fail-closed).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn expected_server_uid(expected: u32) -> u32 {
    let Ok(map) = std::fs::read_to_string("/proc/self/uid_map") else {
        return expected;
    };
    if uid_is_mapped(&map, expected) {
        return expected;
    }
    let overflow = overflow_uid();
    println!(
        "listener uid {expected} is unmapped in this user namespace; \
         asserting the kernel overflow uid {overflow}"
    );
    overflow
}

/// [`uid_is_mapped`] over an identity map, a single-uid map, a range's two
/// edges, and an empty map.
#[test]
fn uid_is_mapped_reads_the_outside_range_of_each_line() {
    let identity = "         0          0 4294967295\n";
    assert!(uid_is_mapped(identity, 0));
    assert!(uid_is_mapped(identity, 988));
    assert!(uid_is_mapped(identity, u32::MAX - 1));

    let single = "      1000       1000          1\n";
    assert!(uid_is_mapped(single, 1000));
    assert!(!uid_is_mapped(single, 988));
    assert!(!uid_is_mapped(single, 0));

    let range = "0 100000 65536\n";
    assert!(!uid_is_mapped(range, 99_999), "below the range");
    assert!(uid_is_mapped(range, 100_000), "first uid");
    assert!(uid_is_mapped(range, 165_535), "last uid");
    assert!(!uid_is_mapped(range, 165_536), "one past the range");
    assert!(
        !uid_is_mapped(range, 0),
        "inside uid is not the outside uid"
    );

    assert!(!uid_is_mapped("", 0));
}

/// b3: the real lookup on two uids. This process connects to a listener of
/// another uid (root by default; `TRUSTY_PRESENCE_ROOT_LISTENER_UID`
/// overrides): the client end names this euid. The server end names that
/// uid when this user namespace maps it, else the kernel overflow uid.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
#[ignore = "needs a root loopback listener"]
fn a_real_root_owned_peer_is_seen_as_root() {
    let server = root_listener();
    let expected: u32 =
        std::env::var("TRUSTY_PRESENCE_ROOT_LISTENER_UID").map_or(0, |v| v.parse().expect("uid"));
    assert_ne!(
        own_euid(),
        expected,
        "run this as a user other than {expected}"
    );
    let stream = TcpStream::connect(server).expect("connect to the root listener");
    let client = stream.local_addr().expect("client addr");
    assert_eq!(
        uid_of_client(server, client),
        Some(own_euid()),
        "client end"
    );
    // The server end is listed once the listener has accepted (Linux shows
    // an unaccepted socket with inode 0).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let server_end = loop {
        let uid = uid_of_client(client, server);
        if uid.is_some() || std::time::Instant::now() > deadline {
            break uid;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    // #13963: /proc/net/tcp prints an unmapped owner as the overflow uid.
    assert_eq!(
        server_end,
        Some(expected_server_uid(expected)),
        "server end {server}"
    );
}

/// Writes this Mac's table, filtered to loopback records, to
/// `TRUSTY_PCBLIST64_DUMP`, for refreshing the b2 fixture. Records whose
/// local end is loopback and whose remote end is loopback, or whose local
/// port is `TRUSTY_PCBLIST64_KEEP_PORT`, are kept whole; the header and
/// trailer are kept as read. Record the expected uids from
/// `netstat -anv -p tcp` and `ps -o uid= -p <pid>`, never from the bytes.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "writes a fixture; run by hand on a Mac"]
fn dump_pcblist64_fixture() {
    let out = std::env::var("TRUSTY_PCBLIST64_DUMP").expect("TRUSTY_PCBLIST64_DUMP");
    let keep: Option<u16> = std::env::var("TRUSTY_PCBLIST64_KEEP_PORT")
        .ok()
        .map(|v| v.parse().expect("port"));
    let table = macos::pcblist().expect("read pcblist64");
    let records = macos::records(&table).expect("well-formed table");
    let mut buf = table[..macos::XINPGEN_LEN].to_vec();
    for rec in &records {
        let Some((local, remote, uid)) = macos::parse(rec) else {
            continue;
        };
        let loopback = remote.ip().is_loopback() || Some(local.port()) == keep;
        if local.ip().is_loopback() && loopback {
            println!("{local} -> {remote} so_uid={uid}");
            buf.extend_from_slice(rec);
        }
    }
    buf.extend_from_slice(&table[table.len() - macos::XINPGEN_LEN..]);
    std::fs::write(&out, &buf).expect("write fixture");
}
