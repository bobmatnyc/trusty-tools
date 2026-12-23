//! Unit tests for the #12840 start socket gate: the decision and the record.

use super::*;

/// #12840: only a production data dir on a socket other than its own is
/// refused; an isolated data dir may bind any socket.
#[test]
fn only_a_production_dir_on_another_socket_is_refused() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    let own = dir.join(SOCKET_FILE_NAME);
    let other = tmp.path().join("console").join("trusty-search.sock");

    assert_eq!(production_socket_mismatch(dir, true, &own), None);
    assert_eq!(
        production_socket_mismatch(dir, true, &other),
        Some(dir.join(SOCKET_FILE_NAME))
    );
    // Isolated: any socket is fine.
    assert_eq!(production_socket_mismatch(dir, false, &other), None);
    // A spelling of the same path (`.` segment) is the same socket.
    let dotted = dir.join(".").join(SOCKET_FILE_NAME);
    assert_eq!(production_socket_mismatch(dir, true, &dotted), None);
}

/// #12840: a socket shaped like the one an override yields, under another
/// directory, is a mismatch for the production dir. The env path itself is
/// `a_data_dir_override_without_trusty_data_dir_is_refused_before_the_lock`.
#[test]
fn a_console_shaped_socket_is_a_production_mismatch() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let production_dir = tmp.path().join("prod");
    std::fs::create_dir_all(&production_dir).expect("mkdir");
    // The socket the shared derivation yields under an override.
    let console_socket = tmp
        .path()
        .join("ta-console-data")
        .join("trusty-search")
        .join(SOCKET_FILE_NAME);
    assert!(production_socket_mismatch(&production_dir, true, &console_socket).is_some());
}

/// #12840: the seam marks exactly its directory as production; a tempdir is
/// not production without it.
#[test]
fn a_seamed_dir_is_production_and_a_tempdir_is_not() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    assert!(!is_production_dir(dir, None));
    assert!(is_production_dir(dir, Some(dir.as_os_str())));
    let other = tempfile::tempdir().expect("tempdir");
    assert!(!is_production_dir(dir, Some(other.path().as_os_str())));
    assert!(!is_production_dir(dir, Some(std::ffi::OsStr::new(""))));
}

/// #12840: the gate's default bind socket is the daemon's own rule for an
/// explicit data dir.
#[test]
fn the_default_bind_socket_matches_the_daemons_rule() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().as_os_str();
    assert_eq!(
        bind_socket_under(Some(dir)).expect("gate rule"),
        crate::service::socket::resolve_socket_path(Some(dir)).expect("daemon rule")
    );
}

/// #12840: the holder's record reads back for its own pid and no other.
#[test]
fn a_written_record_reads_back_for_its_pid_only() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let socket = tmp.path().join(SOCKET_FILE_NAME);
    write_socket_record(tmp.path(), 4242, &socket).expect("write record");
    assert_eq!(
        read_holder_socket(tmp.path(), 4242),
        HolderSocket::Recorded(socket)
    );
    assert_eq!(read_holder_socket(tmp.path(), 4243), HolderSocket::Unknown);
}

/// #12840: a record a crashed holder left is never reported for the live one.
#[test]
fn a_stale_record_from_another_pid_is_unknown() {
    assert_eq!(
        parse_socket_record("111\n/tmp/old.sock\n", 222),
        HolderSocket::Unknown
    );
}

/// #12840: a malformed record reads as unknown, never as an error.
#[test]
fn a_malformed_record_is_unknown() {
    for raw in ["", "abc\n/x.sock", "222\n", "222\n   \n"] {
        assert_eq!(
            parse_socket_record(raw, 222),
            HolderSocket::Unknown,
            "{raw:?}"
        );
    }
}

/// #12840: an older holder writes no record; its socket is unknown and the
/// message still names its pid.
#[test]
fn an_older_holder_without_a_record_is_named_with_an_unknown_socket() {
    let tmp = tempfile::tempdir().expect("tempdir");
    assert_eq!(read_holder_socket(tmp.path(), 77), HolderSocket::Unknown);
    let refusal = StartSocketRefused {
        data_dir: tmp.path().to_path_buf(),
        bind_socket: "/tmp/console/trusty-search.sock".into(),
        production_socket: tmp.path().join(SOCKET_FILE_NAME),
        holder: Some(LockHolderInfo {
            pid: 77,
            socket: HolderSocket::Unknown,
        }),
    };
    let text = refusal.to_string();
    assert!(text.contains("pid 77"), "{text}");
    assert!(text.contains("socket is unknown"), "{text}");
}

/// #12840: the refusal names both sockets, the holder's pid and its socket.
#[test]
fn the_refusal_names_the_holder_pid_and_socket() {
    let refusal = StartSocketRefused {
        data_dir: "/data/trusty-search".into(),
        bind_socket: "/console/trusty-search.sock".into(),
        production_socket: "/data/trusty-search/trusty-search.sock".into(),
        holder: Some(LockHolderInfo {
            pid: 1252,
            socket: HolderSocket::Recorded("/data/trusty-search/trusty-search.sock".into()),
        }),
    };
    let text = refusal.to_string();
    assert!(text.contains("pid 1252"), "{text}");
    assert!(
        text.contains("serves socket /data/trusty-search/trusty-search.sock"),
        "{text}"
    );
    assert!(
        text.contains("on socket /console/trusty-search.sock"),
        "{text}"
    );
    let none = StartSocketRefused {
        holder: None,
        ..refusal
    };
    assert!(none.to_string().contains("no daemon holds"), "{none}");
}
