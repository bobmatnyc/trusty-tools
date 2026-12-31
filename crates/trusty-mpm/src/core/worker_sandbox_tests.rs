//! Tests for the worker session's default trusty-memory store deny (#14843).

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{
    memory_store_deny_paths, real_path, seatbelt_profile, worker_launch_sandbox, worker_marked,
    worker_policy,
};
use crate::core::session_launch::SandboxInputs;

/// A canonical temp dir: the seatbelt and the deny list see real paths.
fn scratch() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonical");
    (dir, root)
}

/// Create `rel` under `root` as a file, after its parent dirs.
fn touch(root: &Path, rel: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
    std::fs::write(path, b"").expect("write");
}

/// The text entries of the list at `pointer`.
fn strings(value: &Value, pointer: &str) -> Vec<String> {
    value
        .pointer(pointer)
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("{pointer} is a list: {value}"))
        .iter()
        .map(|v| v.as_str().expect("text").to_owned())
        .collect()
}

/// #14843: with `palaces/` in place, the deny names it, the backups and the
/// pre-migration copies, and never the socket, its lock or `start.lock`,
/// which the CLI and the MCP bridge open to reach the daemon.
#[test]
fn the_store_deny_covers_palaces_and_spares_the_client_files_14843() {
    let (_dir, data) = scratch();
    for rel in [
        "palaces/p/kg.redb",
        "palaces/p/palace.json",
        "backups/b/kg.redb",
        "palaces.pre-0.36.0/p/kg.db",
        "errors.jsonl",
        "trusty-memory.sock",
        "trusty-memory.sock.lock",
        "start.lock",
    ] {
        touch(&data, rel);
    }
    let deny = memory_store_deny_paths(&data);
    for want in ["palaces", "backups", "palaces.pre-0.36.0", "errors.jsonl"] {
        assert!(deny.contains(&data.join(want)), "{want}: {deny:?}");
    }
    for client in [
        "trusty-memory.sock",
        "trusty-memory.sock.lock",
        "start.lock",
    ] {
        let path = data.join(client);
        assert!(
            !deny.iter().any(|d| path.starts_with(d)),
            "{client} must stay reachable: {deny:?}"
        );
    }
    assert!(!deny.contains(&data), "the data dir itself is not denied");
}

/// #14843: with no `palaces/` (the store at the data dir root), each palace
/// dir is denied, and so is `palaces`, before it exists; a data dir that
/// does not exist yet still denies `palaces`.
#[test]
fn a_root_layout_denies_each_palace_and_the_future_palaces_dir_14843() {
    let (_dir, root) = scratch();
    let data = root.join("trusty-memory");
    assert_eq!(memory_store_deny_paths(&data), vec![data.join("palaces")]);
    touch(&data, "p1/kg.redb");
    touch(&data, "p2/l1_cache.json");
    touch(&data, "trusty-memory.sock");
    let deny = memory_store_deny_paths(&data);
    assert_eq!(
        deny,
        vec![data.join("p1"), data.join("p2"), data.join("palaces")]
    );
}

/// #14843 (Architect decision 1): a worker launch without the opt-in is
/// sandboxed with the narrow policy: no command leaves the sandbox, and it
/// keeps every socket, local binding, `~/.ssh`, a home-wide write, its env
/// and an unfiltered host list (no `strictAllowlist`).
/// Red at 86cf7922ad: the launch carried the full agent role, which allows
/// only tm's sockets, denies `~/.ssh` and sets `strictAllowlist`.
#[test]
fn a_worker_launch_gets_the_narrow_policy_14843() {
    let (_dir, root) = scratch();
    let (ws, home) = (root.join("ws"), root.join("home"));
    for dir in [&ws, &home] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }
    let payload = worker_launch_sandbox(false, None, &ws, Some(&home)).expect("a payload");
    for (pointer, want) in [
        ("/sandbox/enabled", json!(true)),
        ("/sandbox/allowUnsandboxedCommands", json!(false)),
        ("/sandbox/failIfUnavailable", json!(false)),
        ("/sandbox/credentials/preset", json!("none")),
        ("/sandbox/network/allowAllUnixSockets", json!(true)),
        ("/sandbox/network/allowLocalBinding", json!(true)),
    ] {
        assert_eq!(
            payload.pointer(pointer),
            Some(&want),
            "{pointer}: {payload}"
        );
    }
    for absent in [
        "/sandbox/network/strictAllowlist",
        "/env",
        "/sandbox/network/allowUnixSockets",
    ] {
        assert!(payload.pointer(absent).is_none(), "{absent}: {payload}");
    }
    let read = strings(&payload, "/sandbox/filesystem/denyRead");
    assert!(!read.iter().any(|p| p.contains(".ssh")), "{read:?}");
    let write = strings(&payload, "/sandbox/filesystem/allowWrite");
    assert!(write.contains(&home.display().to_string()), "{write:?}");
}

/// #14843: the narrow policy denies exactly the store paths it is given, on
/// both channels, and nothing else.
#[test]
fn the_narrow_policy_denies_only_the_store_14843() {
    let (_dir, root) = scratch();
    let store = root.join("data/trusty-memory/palaces");
    let mut inputs = SandboxInputs::new(root.join("ws"), root.join("home"));
    inputs.memory_store_deny = vec![store.clone()];
    let payload = worker_policy(&inputs);
    let text = store.display().to_string();
    for key in ["denyRead", "denyWrite"] {
        let list = strings(&payload, &format!("/sandbox/filesystem/{key}"));
        assert_eq!(list, vec![text.clone()], "{key}");
    }
    let rules = strings(&payload, "/permissions/deny");
    let want: Vec<String> = ["Read", "Edit"]
        .iter()
        .flat_map(|tool| [format!("{tool}(/{text})"), format!("{tool}(/{text}/**)")])
        .collect();
    assert_eq!(rules, want);
}

/// #14843 fix c: only exactly `1` marks a worker.
#[test]
fn only_exactly_one_marks_a_worker_14843() {
    use std::ffi::OsStr;
    assert!(worker_marked(Some(OsStr::new("1"))));
    for value in [
        None,
        Some(OsStr::new("")),
        Some(OsStr::new("0")),
        Some(OsStr::new("true")),
    ] {
        assert!(!worker_marked(value), "{value:?}");
    }
}

/// #14843: a worker launch with no home is refused, never started
/// unsandboxed.
#[test]
fn a_worker_launch_with_no_home_is_refused_14843() {
    let (_dir, root) = scratch();
    assert!(worker_launch_sandbox(false, None, &root, None).is_err());
    assert!(worker_launch_sandbox(true, Some("1"), &root, None).is_err());
}

/// #14843: the stand-in's profile carries every deny entry of the payload,
/// escaped, and allows everything else.
#[test]
fn the_seatbelt_profile_carries_every_deny_entry_14843() {
    let payload = json!({"sandbox": {"filesystem": {
        "denyRead": ["/h/.ssh", "/d/palaces"],
        "denyWrite": ["/d/palaces", "/q/a\"b"],
    }}});
    let profile = seatbelt_profile(&payload).expect("a profile");
    assert!(
        profile.starts_with("(version 1)\n(allow default)\n"),
        "{profile}"
    );
    for line in [
        r#"(deny file-read* (subpath "/h/.ssh"))"#,
        r#"(deny file-read* (subpath "/d/palaces"))"#,
        r#"(deny file-write* (subpath "/d/palaces"))"#,
        r#"(deny file-write* (subpath "/q/a\"b"))"#,
    ] {
        assert!(profile.lines().any(|l| l == line), "{line}: {profile}");
    }
}

/// #14843: a payload with no `denyRead` list gives no profile, so a stand-in
/// is never run under a profile that denies nothing.
#[test]
fn a_payload_with_no_deny_list_gives_no_profile_14843() {
    assert!(seatbelt_profile(&json!({})).is_err());
    let bad = json!({"sandbox": {"filesystem": {"denyRead": [1]}}});
    assert!(seatbelt_profile(&bad).is_err());
}

/// #14843 named gap: the worker policy has no rule against launchd. A
/// `launchctl submit` or `launchctl asuser` job, or a LaunchAgent, runs as
/// launchd's child outside the seatbelt, so it can still open the store.
/// This test pins that the gap is open; closing it must change it.
#[test]
fn the_launchd_escape_is_not_closed_14843() {
    let (_dir, root) = scratch();
    let (ws, home) = (root.join("ws"), root.join("home"));
    for dir in [&ws, &home] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }
    let payload = worker_launch_sandbox(false, None, &ws, Some(&home)).expect("a payload");
    let deny = strings(&payload, "/permissions/deny");
    assert!(
        !deny.iter().any(|rule| rule.contains("launchctl")),
        "a launchctl rule now exists; update the #14843 gap docs: {deny:?}"
    );
    let write = strings(&payload, "/sandbox/filesystem/denyWrite");
    assert!(
        !write.iter().any(|p| p.ends_with("LaunchAgents")),
        "a LaunchAgents deny now exists; update the #14843 gap docs: {write:?}"
    );
}

/// #14843: a path that does not exist yet keeps its missing tail, below the
/// real path of its nearest existing ancestor; on macOS `/tmp` and
/// `/var/folders` resolve to their `/private` targets.
#[test]
fn real_path_resolves_the_nearest_existing_ancestor_14843() {
    let (_dir, root) = scratch();
    std::fs::create_dir_all(root.join("real")).expect("mkdir");
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join("real"), root.join("link")).expect("symlink");
    #[cfg(unix)]
    assert_eq!(
        real_path(&root.join("link/a/b")),
        root.join("real/a/b"),
        "missing tail under a symlinked parent"
    );
    assert_eq!(real_path(&root.join("real")), root.join("real"));
    #[cfg(target_os = "macos")]
    {
        let tail = "trusty-14843-absent/trusty-memory";
        assert_eq!(
            real_path(&Path::new("/tmp").join(tail)),
            Path::new("/private/tmp").join(tail)
        );
        let folders = std::env::temp_dir();
        if folders.starts_with("/var/folders") {
            assert!(real_path(&folders.join(tail)).starts_with("/private/var/folders"));
        }
    }
}
