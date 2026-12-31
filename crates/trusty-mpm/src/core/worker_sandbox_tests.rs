//! Tests for the worker session's default trusty-memory store deny (#14843).

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{
    loosening, memory_store_deny_paths, real_path, sandbox_backend_gap_at, seatbelt_profile,
    worker_launch_sandbox, worker_launch_sandbox_in, worker_marked, worker_policy,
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
/// keeps every socket, local binding, `~/.ssh`, a write anywhere (`/`), its
/// env and an unfiltered host list (no `strictAllowlist`).
/// Red at 86cf7922ad: the launch carried the full agent role, which allows
/// only tm's sockets, denies `~/.ssh` and sets `strictAllowlist`. Red at
/// a7fa726777 (fix round item 4): `allowWrite` named the home and temp dirs.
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
    assert_eq!(write, vec!["/".to_owned()], "a write anywhere, as today");
}

/// #14843: the narrow policy denies exactly the store paths it is given, on
/// both channels, and nothing else.
#[test]
fn the_narrow_policy_denies_only_the_store_14843() {
    let (_dir, root) = scratch();
    let store = root.join("data/trusty-memory/palaces");
    let mut inputs = SandboxInputs::new(root.join("ws"), root.join("home"));
    inputs.memory_store_deny = vec![store.clone()];
    let payload = worker_policy(&inputs, &[], &[]);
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

/// #14843 fix round, item 2: a worker cannot write the settings tiers its
/// next launch reads, nor the MCP files: each is in `denyWrite` and has an
/// `Edit` rule, and none is denied for reading.
/// Red at a7fa726777: the worker policy denied only the store.
#[test]
fn a_worker_cannot_write_its_settings_tiers_14843() {
    let (_dir, root) = scratch();
    let (ws, home, config) = (root.join("ws"), root.join("home"), root.join("cfg"));
    for dir in [&ws, &home, &config] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }
    let tiers = [
        ws.join(".claude/settings.json"),
        ws.join(".claude/settings.local.json"),
        ws.join(".mcp.json"),
        home.join(".claude/settings.json"),
        home.join(".claude.json"),
    ];
    let payload = worker_launch_sandbox(false, None, &ws, Some(&home)).expect("a payload");
    let write = strings(&payload, "/sandbox/filesystem/denyWrite");
    let read = strings(&payload, "/sandbox/filesystem/denyRead");
    let rules = strings(&payload, "/permissions/deny");
    for file in &tiers {
        let text = file.display().to_string();
        assert!(write.contains(&text), "denyWrite lacks {text}: {write:?}");
        assert!(!read.contains(&text), "{text} stays readable: {read:?}");
        let rule = format!("Edit(/{text})");
        assert!(rules.contains(&rule), "{rule}: {rules:?}");
    }
    let relocated =
        worker_launch_sandbox_in(false, None, &ws, Some(&home), Some(&config)).expect("a payload");
    let write = strings(&relocated, "/sandbox/filesystem/denyWrite");
    for file in [config.join("settings.json"), config.join(".claude.json")] {
        let text = file.display().to_string();
        assert!(write.contains(&text), "denyWrite lacks {text}: {write:?}");
    }
}

/// #14843 fix round, item 2: a worker launch is refused when its user,
/// project or local tier loosens the store deny, and goes ahead under a tier
/// that does not.
/// Red at a7fa726777: the launch read no tier and went ahead.
#[test]
#[serial_test::serial]
fn a_tier_that_loosens_the_deny_refuses_the_worker_launch_14843() {
    use crate::secret_source::test_env::EnvVarGuard;
    let (_dir, root) = scratch();
    let (ws, home) = (root.join("ws"), root.join("home"));
    for dir in [ws.join(".claude"), home.join(".claude")] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }
    let data = root.join("data");
    let _env = EnvVarGuard::set(trusty_common::data_dir::DATA_DIR_OVERRIDE_ENV, &data);
    let palaces = data.join("trusty-memory/palaces").display().to_string();
    let bad = [
        json!({"sandbox": {"excludedCommands": ["cat"]}}),
        json!({"sandbox": {"enabled": false}}),
        json!({"sandbox": {"allowUnsandboxedCommands": true}}),
        json!({"sandbox": {"filesystem": {"disabled": true}}}),
        json!({"sandbox": {"filesystem": {"allowRead": [palaces.clone()]}}}),
        json!({"sandbox": {"filesystem": {"allowRead": ["/**"]}}}),
        json!({"sandbox": {"filesystem": {"allowRead": ["relative/dir"]}}}),
    ];
    let tiers = [
        home.join(".claude/settings.json"),
        ws.join(".claude/settings.json"),
        ws.join(".claude/settings.local.json"),
    ];
    for tier in &tiers {
        for body in &bad {
            std::fs::write(tier, body.to_string()).expect("write tier");
            let got = worker_launch_sandbox(false, None, &ws, Some(&home));
            assert!(got.is_err(), "{}: {body} must refuse", tier.display());
            let why = got.expect_err("refused");
            assert!(why.contains("loosens"), "{why}");
        }
        let fine = json!({"sandbox": {"excludedCommands": [],
            "filesystem": {"allowRead": [root.join("elsewhere").display().to_string()]}}});
        std::fs::write(tier, fine.to_string()).expect("write tier");
        assert!(
            worker_launch_sandbox(false, None, &ws, Some(&home)).is_ok(),
            "{fine}"
        );
        std::fs::write(tier, b"{}").expect("reset tier");
    }
    let home_rel = json!({"sandbox": {"filesystem": {"allowRead": ["~/x"]}}});
    assert!(loosening(&home_rel, &home, &[home.join("x/palaces")]).is_some());
}

/// #14843 (Architect ruling 05:03Z): a host with no sandbox backend is named,
/// so the fail-permissive launch is reported: on Linux a PATH with no
/// `bwrap` or `socat` names both; on macOS the answer follows
/// `/usr/bin/sandbox-exec`.
#[test]
fn a_missing_sandbox_backend_is_named_14843() {
    let (_dir, empty) = scratch();
    let gap = sandbox_backend_gap_at(Some(empty.as_os_str()));
    if cfg!(target_os = "linux") {
        let why = gap.expect("a gap");
        assert!(why.contains("bwrap") && why.contains("socat"), "{why}");
    } else if cfg!(target_os = "macos") {
        let present = std::path::Path::new("/usr/bin/sandbox-exec").is_file();
        assert_eq!(gap.is_none(), present, "{gap:?}");
    } else {
        assert!(gap.is_some());
    }
}

/// A workspace, a home and a relocated config dir under `root`, and a
/// binary at `root/real/<name>` reached through the symlink `root/bin/<name>`;
/// returns (ws, home, config, link, real).
#[cfg(unix)]
fn linked_binary(root: &Path, name: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
    let (ws, home, config) = (root.join("ws"), root.join("home"), root.join("cfg"));
    for dir in [&ws, &home, &config, &root.join("real"), &root.join("bin")] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }
    let real = root.join("real").join(name);
    std::fs::write(&real, b"#!/bin/sh\n").expect("binary");
    let link = root.join("bin").join(name);
    std::os::unix::fs::symlink(&real, &link).expect("symlink");
    (ws, home, config, link, real)
}

/// #14843 (critic H1): the hook command in the user tier is a symlink; its
/// real file and the link itself are in `denyWrite` and have `Edit` rules,
/// so the worker can neither overwrite the binary nor repoint the link.
/// Red at 33ecad51c2: the write deny named no binary. Runs there: it calls
/// only `worker_launch_sandbox_in` and reads the payload JSON.
#[test]
#[cfg(unix)]
fn the_hook_binary_real_path_is_in_deny_write_14843() {
    let (_dir, root) = scratch();
    let (ws, home, config, link, real) = linked_binary(&root, "tm-hook");
    let command = format!("'{}' hook pre-tool-use", link.display());
    let hooks =
        json!({"hooks": {"PreToolUse": [{"hooks": [{"type": "command", "command": command}]}]}});
    std::fs::write(config.join("settings.json"), hooks.to_string()).expect("tier");
    let payload =
        worker_launch_sandbox_in(false, None, &ws, Some(&home), Some(&config)).expect("a payload");
    let write = strings(&payload, "/sandbox/filesystem/denyWrite");
    let rules = strings(&payload, "/permissions/deny");
    for path in [&real, &link] {
        let text = path.display().to_string();
        assert!(write.contains(&text), "denyWrite lacks {text}: {write:?}");
        let rule = format!("Edit(/{text})");
        assert!(rules.contains(&rule), "{rule}: {rules:?}");
    }
}

/// #14843 (critic H1): an MCP server command in the session's config dir
/// `.claude.json` and one in the project `.mcp.json` are in `denyWrite`,
/// through their symlinks.
/// Red at 33ecad51c2: the write deny named no binary. Runs there: it calls
/// only `worker_launch_sandbox_in` and reads the payload JSON.
#[test]
#[cfg(unix)]
fn an_mcp_server_binary_is_in_deny_write_14843() {
    let (_dir, root) = scratch();
    let (ws, home, config, link, real) = linked_binary(&root, "trusty-memory");
    let other = root.join("real/search-server");
    std::fs::write(&other, b"#!/bin/sh\n").expect("binary");
    let servers = json!({"mcpServers": {"trusty-memory": {"command": link.display().to_string(), "args": []}}});
    std::fs::write(config.join(".claude.json"), servers.to_string()).expect("claude.json");
    let project = json!({"mcpServers": {"search": {"command": other.display().to_string()}}});
    std::fs::write(ws.join(".mcp.json"), project.to_string()).expect(".mcp.json");
    let payload =
        worker_launch_sandbox_in(false, None, &ws, Some(&home), Some(&config)).expect("a payload");
    let write = strings(&payload, "/sandbox/filesystem/denyWrite");
    for path in [&real, &link, &other] {
        let text = path.display().to_string();
        assert!(write.contains(&text), "denyWrite lacks {text}: {write:?}");
    }
}

/// #14843 (critic H2): the host-list override the next launch reads is in
/// `denyWrite` and has an `Edit` rule.
/// Red at 33ecad51c2: the override was writable. Runs there: it calls only
/// `worker_launch_sandbox_in`, `worker_domains::override_path` and
/// `real_path`, all present at that commit.
#[test]
fn the_host_list_override_is_in_deny_write_14843() {
    let (_dir, root) = scratch();
    let (ws, home) = (root.join("ws"), root.join("home"));
    for dir in [&ws, &home] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }
    let file = crate::core::worker_domains::override_path().expect("tm's config dir resolves");
    let text = real_path(&file).display().to_string();
    let payload = worker_launch_sandbox_in(false, None, &ws, Some(&home), None).expect("a payload");
    let write = strings(&payload, "/sandbox/filesystem/denyWrite");
    assert!(write.contains(&text), "denyWrite lacks {text}: {write:?}");
    let rules = strings(&payload, "/permissions/deny");
    let rule = format!("Edit(/{text})");
    assert!(rules.contains(&rule), "{rule}: {rules:?}");
}

/// #14843 (H1b): a hook command named by a bare name resolves in the second
/// `PATH` directory; `<first>/<name>`, where a worker would plant a file of
/// that name, is in `denyWrite` and has an `Edit` rule, as is the match.
/// Red at f3b5de172b: only the match was denied. Runs there: it calls only
/// `worker_launch_sandbox_in` and `real_path`, and sets `PATH`.
#[test]
#[cfg(unix)]
#[serial_test::serial]
fn a_shadow_ahead_of_the_match_is_in_deny_write_14843() {
    use crate::secret_source::test_env::EnvVarGuard;
    use std::os::unix::fs::PermissionsExt;
    let (_dir, root) = scratch();
    let name = "shadow-hook-14843";
    let (ws, home, config) = (root.join("ws"), root.join("home"), root.join("cfg"));
    let (shadow, bin) = (root.join("shadow"), root.join("bin"));
    for dir in [&ws, &home, &config, &shadow, &bin] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }
    let real = bin.join(name);
    std::fs::write(&real, b"#!/bin/sh\n").expect("binary");
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let command = format!("{name} pre-tool-use");
    let hooks =
        json!({"hooks": {"PreToolUse": [{"hooks": [{"type": "command", "command": command}]}]}});
    std::fs::write(config.join("settings.json"), hooks.to_string()).expect("tier");
    // The live PATH stays after the two, so a parallel test still finds its tools.
    let mut path = vec![shadow.clone(), bin.clone()];
    if let Some(live) = std::env::var_os("PATH") {
        path.extend(std::env::split_paths(&live));
    }
    let _path = EnvVarGuard::set("PATH", std::env::join_paths(path).expect("join PATH"));
    let payload =
        worker_launch_sandbox_in(false, None, &ws, Some(&home), Some(&config)).expect("a payload");
    let write = strings(&payload, "/sandbox/filesystem/denyWrite");
    let rules = strings(&payload, "/permissions/deny");
    for file in [real_path(&shadow.join(name)), real] {
        let text = file.display().to_string();
        assert!(write.contains(&text), "denyWrite lacks {text}: {write:?}");
        let rule = format!("Edit(/{text})");
        assert!(rules.contains(&rule), "{rule}: {rules:?}");
    }
}
