//! trusty-review is installed only on request, through the real binary (#13770).
//!
//! Why: bare `tctl install`, `upgrade`, `status`, `stack health`, `stack
//! doctor`, `config` and `ensure` treated trusty-review as a default member,
//! so a host that never asked for it got it, or read as broken without it.
//! What: runs the binary with `env_clear`, a temp `HOME`/`CARGO_HOME`/`TMPDIR`,
//! every proxy pointed at a closed loopback port (no request leaves the host)
//! and `PATH` holding only stub tools. trusty-review is either absent or a
//! broken stub (`exit 1`) in `$CARGO_HOME/bin`, which still counts as present.
//! Test: `bare_install_previews_skip_an_absent_review_13770`,
//! `bare_upgrade_and_updates_skip_an_absent_review_and_reach_a_broken_one_13770`,
//! `bare_runs_still_reach_a_non_executable_review_13770`,
//! `status_and_stack_sweeps_list_no_absent_review_13770`,
//! `bare_config_does_not_fail_on_an_absent_review_13770`,
//! `ensure_adds_no_review_entry_without_the_binary_13770`.

#![cfg(unix)]

use std::path::Path;
use std::process::Command;

/// A loopback port with no listener: bind, read the port, drop the socket.
fn closed_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    listener.local_addr().expect("local addr").port()
}

/// Writes a mode-0755 `#!/bin/sh` stub named `name` into `dir`.
fn stub(dir: &Path, name: &str, body: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write stub");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod stub");
}

/// Whether the host under test holds a trusty-review binary.
#[derive(Clone, Copy, Debug)]
enum Review {
    Absent,
    /// Present in `$CARGO_HOME/bin` but every invocation exits 1.
    Broken,
    /// Present in `$CARGO_HOME/bin` with mode 0644: it lost its exec bit.
    NotExecutable,
}

/// The run's exit code, stdout, stderr, and the sandbox kept for inspection.
struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    sandbox: tempfile::TempDir,
}

/// `trusty-installer <args>` in a fresh sandbox. `stubs` go on `PATH`.
fn tctl(review: Review, stubs: &[(&str, &str)], args: &[&str]) -> Run {
    let sandbox = tempfile::tempdir().expect("tempdir");
    let root = sandbox.path();
    for dir in ["home", "cargo/bin", "tmp", "bin", "data", "cwd"] {
        std::fs::create_dir_all(root.join(dir)).expect("mkdir");
    }
    // #13454: `ensure` patches `.mcp.json` only inside a project folder.
    std::fs::write(root.join("cwd/.project-root"), "").expect("write marker");
    for (name, body) in stubs {
        stub(&root.join("bin"), name, body);
    }
    match review {
        Review::Absent => {}
        Review::Broken => stub(&root.join("cargo/bin"), "trusty-review", "exit 1"),
        Review::NotExecutable => {
            let path = root.join("cargo/bin/trusty-review");
            std::fs::write(&path, "#!/bin/sh\nexit 1\n").expect("write stub");
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
                .expect("chmod stub");
        }
    }
    let path = format!("{}:/usr/bin:/bin", root.join("bin").display());
    let proxy = format!("http://127.0.0.1:{}", closed_port());
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_trusty-installer"));
    cmd.env_clear()
        .env("PATH", path)
        .env("HOME", root.join("home"))
        .env("CARGO_HOME", root.join("cargo"))
        .env("TMPDIR", root.join("tmp"))
        .env("TRUSTY_NO_UPDATE_CHECK", "1")
        .env("TRUSTY_DATA_DIR_OVERRIDE", root.join("data"))
        .env("TRUSTY_SEARCH_SOCKET", root.join("search.sock"))
        .env("TRUSTY_MEMORY_SOCKET", root.join("memory.sock"))
        .current_dir(root.join("cwd"));
    for var in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        cmd.env(var, &proxy);
    }
    let out = cmd.args(args).output().expect("spawn trusty-installer");
    Run {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        sandbox,
    }
}

/// The `member` field of each row in a `--json` report's `members` array.
fn members(run: &Run) -> Vec<String> {
    let v: serde_json::Value = serde_json::from_str(&run.stdout)
        .unwrap_or_else(|e| panic!("json ({e}):\n{}\n{}", run.stdout, run.stderr));
    v["members"]
        .as_array()
        .unwrap_or_else(|| panic!("no members array: {v}"))
        .iter()
        .map(|m| m["member"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// Why (#13770): bare `tctl install` and `tctl install agents` selected
/// trusty-review on a host without it.
/// What: their `--dry-run` previews (the same selection a real install
/// fetches) name no trusty-review and exit 0; `tctl install trusty-review
/// --dry-run` lists search, analyze and review; with a broken review on the
/// host, the bare preview still lists it.
/// Test: This is the test.
#[test]
fn bare_install_previews_skip_an_absent_review_13770() {
    for args in [
        &["--json", "install", "--dry-run"][..],
        &["--json", "install", "agents", "--dry-run"][..],
    ] {
        let run = tctl(Review::Absent, &[], args);
        assert_eq!(run.code, Some(0), "{args:?}: {}", run.stderr);
        let names = members(&run);
        assert!(!names.is_empty(), "{args:?}");
        assert!(
            !names.contains(&"trusty-review".to_owned()),
            "{args:?}: {names:?}"
        );
    }
    let named = tctl(
        Review::Absent,
        &[],
        &["--json", "install", "trusty-review", "--dry-run"],
    );
    assert_eq!(named.code, Some(0), "{}", named.stderr);
    assert_eq!(
        members(&named),
        ["trusty-search", "trusty-analyze", "trusty-review"]
    );
    let broken = tctl(Review::Broken, &[], &["--json", "install", "--dry-run"]);
    assert!(members(&broken).contains(&"trusty-review".to_owned()));
}

/// Why (#13770): bare `tctl upgrade` and `tctl updates` looked trusty-review
/// up and offered it as an install on a host without it. A present but broken
/// review must still be looked up, so it is repaired.
/// What: with crates.io unreachable every looked-up member is named as a
/// failed lookup. Each run must have stopped at that lookup (non-zero exit,
/// "could not check") before anything else is asserted, so a lookup that
/// succeeds fails the test instead of installing releases into the sandbox.
/// Absent, no output names trusty-review; broken, it is named.
/// Test: This is the test.
#[test]
fn bare_upgrade_and_updates_skip_an_absent_review_and_reach_a_broken_one_13770() {
    for args in [
        &["updates"][..],
        &["upgrade", "--check"][..],
        &["--yes", "upgrade"][..],
    ] {
        let absent = tctl(Review::Absent, &[], args);
        assert_failed_at_lookup(&absent, args);
        assert!(
            absent.stdout.contains("trusty-search"),
            "{args:?}: lookups must be listed\n{}\n{}",
            absent.stdout,
            absent.stderr
        );
        let all = format!("{}{}", absent.stdout, absent.stderr);
        assert!(!all.contains("trusty-review"), "{args:?}:\n{all}");

        let broken = tctl(Review::Broken, &[], args);
        assert_failed_at_lookup(&broken, args);
        assert!(
            broken.stdout.contains("trusty-review"),
            "{args:?}: a broken review must still be looked up\n{}",
            broken.stdout
        );
    }
}

/// Asserts `run` stopped at the crates.io lookup: a non-zero exit and the
/// lookup-failure text. A lookup that got through would go on to install.
fn assert_failed_at_lookup(run: &Run, args: &[&str]) {
    assert!(
        run.code.is_some_and(|c| c != 0) && run.stdout.contains("could not check"),
        "{args:?}: the crates.io lookup must fail (exit {:?})\n{}\n{}",
        run.code,
        run.stdout,
        run.stderr
    );
}

/// Why (#13770 review): presence required the exec bit, so a trusty-review
/// left at mode 0644 by an interrupted write read as absent. Bare upgrade then
/// stopped repairing it and `tctl status` dropped its row.
/// What: with a 0644 trusty-review in `$CARGO_HOME/bin`, `tctl updates` and
/// `tctl --yes upgrade` (lookups failing at the dead proxy) still look it up,
/// and `tctl --json status` still lists it.
/// Test: This is the test.
#[test]
fn bare_runs_still_reach_a_non_executable_review_13770() {
    for args in [&["updates"][..], &["--yes", "upgrade"][..]] {
        let run = tctl(Review::NotExecutable, &[], args);
        assert_failed_at_lookup(&run, args);
        assert!(
            run.stdout.contains("trusty-review"),
            "{args:?}: a non-executable review must still be looked up\n{}",
            run.stdout
        );
    }
    let status = members(&tctl(Review::NotExecutable, &[], &["--json", "status"]));
    assert!(
        status.contains(&"trusty-review".to_owned()),
        "status must keep the row: {status:?}"
    );
}

/// Why (#13770): with trusty-review absent, `tctl status` read `incomplete`,
/// `tctl stack health` `degraded` and `tctl stack doctor` failed its row.
/// What: none of the three `--json` reports carries a trusty-review row when
/// the binary is absent; each still lists trusty-search. With a broken review
/// on the host, each lists it again.
/// Test: This is the test.
#[test]
fn status_and_stack_sweeps_list_no_absent_review_13770() {
    for args in [
        &["--json", "status"][..],
        &["--json", "stack", "health"][..],
        &["--json", "stack", "doctor"][..],
    ] {
        let absent = members(&tctl(Review::Absent, &[], args));
        assert!(
            absent.contains(&"trusty-search".to_owned()),
            "{args:?}: {absent:?}"
        );
        assert!(
            !absent.contains(&"trusty-review".to_owned()),
            "{args:?}: {absent:?}"
        );
        let broken = members(&tctl(Review::Broken, &[], args));
        assert!(
            broken.contains(&"trusty-review".to_owned()),
            "{args:?}: {broken:?}"
        );
    }
}

/// Why (#13770): bare `tctl config` spawned an absent trusty-review and
/// exited 2 on a host where every other member answered.
/// What: every forwardable member but trusty-review is a stub answering
/// `config --json`; bare `tctl --json config` exits 0 with no review row.
/// Test: This is the test.
#[test]
fn bare_config_does_not_fail_on_an_absent_review_13770() {
    let answer = r#"echo '{"scope":"all"}'"#;
    let stubs: Vec<(&str, &str)> = [
        "trusty-search",
        "trusty-memory",
        "trusty-analyze",
        "tga",
        "trusty-events",
        "trusty-console",
        "trusty-mpm",
    ]
    .into_iter()
    .map(|b| (b, answer))
    .collect();
    let run = tctl(Review::Absent, &stubs, &["--json", "config"]);
    assert_eq!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    let names = members(&run);
    assert!(names.contains(&"trusty-search".to_owned()), "{names:?}");
    assert!(!names.contains(&"trusty-review".to_owned()), "{names:?}");
}

/// Why: `ensure` refuses root before any stage (#10320).
fn running_as_root() -> bool {
    // SAFETY: geteuid(2) takes no arguments and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

/// The `mcpServers` keys `tctl ensure` wrote into the sandbox's project folder.
fn mcp_keys(run: &Run) -> Vec<String> {
    let path = run.sandbox.path().join("cwd").join(".mcp.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} ({e}):\n{}", path.display(), run.stdout));
    let v: serde_json::Value = serde_json::from_str(&text).expect("json");
    let mut keys: Vec<String> = v["mcpServers"]
        .as_object()
        .expect("mcpServers")
        .keys()
        .cloned()
        .collect();
    keys.sort();
    keys
}

/// Why (#13770): `tctl ensure` wired a `trusty-review` MCP server into
/// `.mcp.json` on a host without the binary.
/// What: absent, the file holds the other three keys only. #11795: with a
/// broken review on the host it holds the same three; `ensure` never writes
/// a review entry.
/// Test: This is the test.
#[test]
fn ensure_adds_no_review_entry_without_the_binary_13770() {
    if running_as_root() {
        return;
    }
    let absent = tctl(Review::Absent, &[], &["ensure"]);
    assert_eq!(
        mcp_keys(&absent),
        ["trusty-memory", "trusty-mpm", "trusty-search"]
    );
    let broken = tctl(Review::Broken, &[], &["ensure"]);
    assert_eq!(
        mcp_keys(&broken),
        ["trusty-memory", "trusty-mpm", "trusty-search"]
    );
}
