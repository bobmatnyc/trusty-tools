//! `tctl config` skips a member without `config --json` and still fails on a
//! member that breaks (#13764). It ignores an absent internal member (#13859).
//!
//! Why: every shipped member refused the verb, so bare `tctl config` exited 2
//! on a healthy host. The fix must not turn a real failure into a skip.
//!
//! What: runs the real binary with `PATH` holding only stub members in a temp
//! dir, so no installed member is spawned. The environment is set on the child
//! only.
//!
//! Test: this file IS the test.
#![cfg(unix)]

use std::path::Path;
use std::process::Command;

use trusty_installer::commands::stable_set::{stable_set, StableMember};

/// Members `tctl config` spawns.
fn forwarded() -> Vec<StableMember> {
    stable_set()
        .into_iter()
        .filter(StableMember::forwards_contract_verbs)
        .collect()
}

/// Write a stub member that runs `body` for `config --json` only.
fn stub(dir: &Path, binary: &str, body: &str) {
    let script = format!("#!/bin/sh\n[ \"$*\" = 'config --json' ] || exit 99\n{body}\n");
    trusty_common::exec_stub::write_executable(&dir.join(binary), script).expect("write stub");
}

/// Shell that prints `stderr` and exits with `code`.
fn refuse(stderr: &str, code: i32) -> String {
    format!("cat >&2 <<'EOF'\n{stderr}\nEOF\nexit {code}")
}

/// The refusal of a member whose `config` takes no `--json` (trusty-memory).
fn no_json_flag(binary: &str) -> String {
    format!(
        "error: unexpected argument '--json' found\n\n\
         Usage: {binary} config <COMMAND>\n\n\
         For more information, try '--help'."
    )
}

/// Stub every forwarded member without the verb, cycling the three refusals
/// the shipped members print.
fn stub_all_without_the_verb(dir: &Path) {
    for (i, m) in forwarded().iter().enumerate() {
        let b = &m.binary;
        let stderr = match i % 3 {
            0 => format!(
                "error: '{b} config' requires a subcommand but one was not provided\n  \
                 [subcommands: get, set, keys, help]\n\n\
                 Usage: {b} config [OPTIONS] <COMMAND>"
            ),
            1 => no_json_flag(b),
            _ => format!("error: unrecognized subcommand 'config'\n\nUsage: {b} <COMMAND>"),
        };
        stub(dir, b, &refuse(&stderr, 2));
    }
}

/// Run `trusty-installer <args>` against the stubs. Returns (exit code,
/// stdout, stderr).
fn tctl(stubs: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let home = tempfile::tempdir().expect("tempdir");
    tctl_in(home.path(), stubs, args)
}

/// [`tctl`] with a caller-owned `HOME`; the install directory is
/// `<home>/cargo/bin`.
fn tctl_in(home: &Path, stubs: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_trusty-installer"))
        .env_clear()
        // The stubs need `cat`; no trusty binary lives in /bin or /usr/bin.
        .env("PATH", format!("{}:/usr/bin:/bin", stubs.display()))
        .env("HOME", home)
        .env("CARGO_HOME", home.join("cargo"))
        .env("TRUSTY_NO_UPDATE_CHECK", "1")
        .args(args)
        .output()
        .expect("spawn trusty-installer");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// The human line for `member`.
fn line<'a>(stdout: &'a str, member: &str) -> &'a str {
    stdout
        .lines()
        .find(|l| l.split_whitespace().next() == Some(member))
        .unwrap_or_else(|| panic!("no line for {member} in:\n{stdout}"))
}

/// Why (#13764): criterion 1. A healthy host must not exit 2.
/// What: every forwarded member refuses the verb; both outputs exit 0 and
/// report each one as skipped.
/// Test: This is the test.
#[test]
fn bare_config_skips_members_without_the_verb_and_exits_0() {
    let dir = tempfile::tempdir().expect("tempdir");
    stub_all_without_the_verb(dir.path());

    let (code, stdout, stderr) = tctl(dir.path(), &["config"]);
    assert_eq!(code, Some(0), "stdout: {stdout}\nstderr: {stderr}");
    for m in forwarded() {
        let l = line(&stdout, &m.crate_name);
        assert!(l.contains("skipped"), "{l}");
    }

    let (code, stdout, stderr) = tctl(dir.path(), &["--json", "config"]);
    assert_eq!(code, Some(0), "stdout: {stdout}\nstderr: {stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("stdout is JSON");
    assert_eq!(v["all_ok"], true);
    assert_eq!(v["members"], serde_json::json!([]));
    let skipped = v["skipped"].as_array().expect("skipped is an array");
    for m in forwarded() {
        assert!(
            skipped.iter().any(|s| *s == m.crate_name.as_str()),
            "{stdout}"
        );
    }
}

/// Why (#13764): criterion 2. A real failure must never read as a skip.
/// What: `trusty-memory` breaks in each way while every other member lacks the
/// verb; each run exits 2, names it `FAILED`, and leaves it out of `skipped`.
/// Test: This is the test.
#[test]
fn a_member_that_fails_is_never_reported_as_skipped() {
    const MEMBER: &str = "trusty-memory";
    let dir = tempfile::tempdir().expect("tempdir");
    stub_all_without_the_verb(dir.path());

    let cases = [
        ("exit 1", refuse("error: cannot read config.toml", 1)),
        (
            "ambiguous exit 2",
            refuse("error: cannot read config.toml", 2),
        ),
        ("silent exit 2", "exit 2".to_owned()),
        ("refusal text, exit 1", refuse(&no_json_flag(MEMBER), 1)),
        (
            "another command's refusal",
            refuse(&no_json_flag("other-tool"), 2),
        ),
        ("killed by a signal", "kill -9 $$".to_owned()),
        ("invalid JSON", "echo not-json".to_owned()),
    ];
    for (name, body) in &cases {
        stub(dir.path(), MEMBER, body);
        assert_failed(dir.path(), MEMBER, name);
    }

    let path = dir.path().join(MEMBER);
    trusty_common::exec_stub::write_executable(&path, "#!/nonexistent/interpreter\n")
        .expect("write stub");
    assert_failed(dir.path(), MEMBER, "cannot be spawned");

    std::fs::remove_file(&path).expect("remove stub");
    assert_failed(dir.path(), MEMBER, "not installed");
}

/// Assert that both outputs of bare `tctl config` report `member` as failed.
fn assert_failed(stubs: &Path, member: &str, case: &str) {
    let home = tempfile::tempdir().expect("tempdir");
    assert_failed_in(home.path(), stubs, member, case);
}

/// [`assert_failed`] with a caller-owned `HOME`.
fn assert_failed_in(home: &Path, stubs: &Path, member: &str, case: &str) {
    let (code, stdout, stderr) = tctl_in(home, stubs, &["config"]);
    assert_eq!(code, Some(2), "{case}: {stdout}\nstderr: {stderr}");
    let l = line(&stdout, member);
    assert!(
        l.contains("FAILED") && !l.contains("skipped"),
        "{case}: {l}"
    );

    let (code, stdout, stderr) = tctl_in(home, stubs, &["--json", "config"]);
    assert_eq!(code, Some(2), "{case}: {stdout}\nstderr: {stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("stdout is JSON");
    assert_eq!(v["all_ok"], false, "{case}");
    let failed: Vec<_> = v["members"]
        .as_array()
        .expect("members is an array")
        .iter()
        .filter(|m| m["ok"] == false)
        .map(|m| &m["member"])
        .collect();
    assert_eq!(failed, [member], "{case}: {stdout}");
    let skipped = v["skipped"].as_array().expect("skipped is an array");
    assert!(!skipped.iter().any(|s| *s == member), "{case}: {stdout}");
}

/// Why (#5806): a named member with nothing to show is not a success.
/// What: naming only `trusty-memory`, which lacks the verb, exits 3 and names
/// it.
/// Test: This is the test.
#[test]
fn naming_only_a_member_without_the_verb_is_a_usage_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    stub_all_without_the_verb(dir.path());
    let (code, stdout, stderr) = tctl(dir.path(), &["config", "trusty-memory"]);
    assert_eq!(code, Some(3), "stdout: {stdout}\nstderr: {stderr}");
    assert!(stderr.contains("trusty-memory"), "{stderr}");
}

/// Members `tctl config` spawns, split into (installed by `tctl install`,
/// internal).
fn forwarded_by_internal() -> (Vec<StableMember>, Vec<StableMember>) {
    let (internal, installed): (Vec<_>, Vec<_>) = forwarded()
        .into_iter()
        .partition(|StableMember { internal, .. }| *internal);
    assert!(
        !internal.is_empty(),
        "the set has no internal member to test"
    );
    (installed, internal)
}

/// Stub every forwarded member `tctl install` installs as healthy. Internal
/// members stay absent.
fn stub_installed_as_healthy(dir: &Path) {
    for m in forwarded_by_internal().0 {
        stub(dir, &m.binary, "echo '{\"scope\":\"all\"}'");
    }
}

/// Why (#13859): criterion 1. `tctl install` never installs an internal
/// member, so its absence must not fail a host set up by `tctl install`.
/// What: every installed member answers and the internal one is absent; both
/// outputs exit 0, report each installed member as ok, and do not report the
/// internal one at all.
/// Test: This is the test.
#[test]
fn bare_config_ignores_an_absent_internal_member_13859() {
    let dir = tempfile::tempdir().expect("tempdir");
    stub_installed_as_healthy(dir.path());
    let (installed, internal) = forwarded_by_internal();

    let (code, stdout, stderr) = tctl(dir.path(), &["config"]);
    assert_eq!(code, Some(0), "stdout: {stdout}\nstderr: {stderr}");
    for m in &installed {
        assert!(line(&stdout, &m.crate_name).contains(" ok "), "{stdout}");
    }
    for m in &internal {
        assert!(!stdout.contains(&m.crate_name), "{stdout}");
    }

    let (code, stdout, stderr) = tctl(dir.path(), &["--json", "config"]);
    assert_eq!(code, Some(0), "stdout: {stdout}\nstderr: {stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("stdout is JSON");
    assert_eq!(v["all_ok"], true, "{stdout}");
    assert_eq!(
        v["members"].as_array().map(Vec::len),
        Some(installed.len()),
        "{stdout}"
    );
    for m in &internal {
        assert!(!stdout.contains(&m.crate_name), "{stdout}");
    }
}

/// Why (#13859): criterion 2. Only an internal member may be absent.
/// What: from the healthy host above, removes one REQUIRED and one OPTIONAL
/// member `tctl install` installs; each run exits 2 and names it `FAILED`.
/// Test: This is the test.
#[test]
fn bare_config_still_fails_on_an_absent_installed_member_13859() {
    for member in ["trusty-mpm", "trusty-console"] {
        let (installed, _) = forwarded_by_internal();
        assert!(installed.iter().any(|m| m.crate_name == member));
        let dir = tempfile::tempdir().expect("tempdir");
        stub_installed_as_healthy(dir.path());
        std::fs::remove_file(dir.path().join(member)).expect("remove stub");

        let (code, stdout, stderr) = tctl(dir.path(), &["config"]);
        assert_eq!(code, Some(2), "stdout: {stdout}\nstderr: {stderr}");
        let l = line(&stdout, member);
        assert!(
            l.contains("FAILED") && l.contains("not installed"),
            "{member}: {l}"
        );
    }
}

/// Why (#13859): asking for an absent internal member by name keeps its error.
/// What: naming it, alone or beside a healthy member, exits 2 and reports it
/// `FAILED`.
/// Test: This is the test.
#[test]
fn naming_an_absent_internal_member_still_fails_13859() {
    let dir = tempfile::tempdir().expect("tempdir");
    stub_installed_as_healthy(dir.path());
    for m in forwarded_by_internal().1 {
        let name = m.crate_name.as_str();
        for args in [vec!["config", name], vec!["config", "trusty-mpm", name]] {
            let (code, stdout, stderr) = tctl(dir.path(), &args);
            assert_eq!(code, Some(2), "stdout: {stdout}\nstderr: {stderr}");
            assert!(line(&stdout, name).contains("FAILED"), "{stdout}");
        }
    }
}

/// Why (#13859): only a confirmed absence may be ignored. An internal member
/// that is present but broken, or whose presence cannot be read, is a failure.
/// What: from the healthy host above, breaks the internal member in each way;
/// each run exits 2 and names it `FAILED`.
/// Test: This is the test.
#[test]
fn an_internal_member_not_confirmed_absent_still_fails_13859() {
    for m in forwarded_by_internal().1 {
        let name = m.crate_name.as_str();
        let home = tempfile::tempdir().expect("tempdir");
        let dir = tempfile::tempdir().expect("tempdir");
        stub_installed_as_healthy(dir.path());
        let path = dir.path().join(&m.binary);

        stub(dir.path(), &m.binary, "exit 1");
        assert_failed_in(home.path(), dir.path(), name, "exits 1");
        std::fs::remove_file(&path).expect("remove stub");

        std::fs::write(&path, "").expect("write file");
        assert_failed_in(home.path(), dir.path(), name, "not executable");
        std::fs::remove_file(&path).expect("remove file");

        std::os::unix::fs::symlink("/nonexistent", &path).expect("symlink");
        assert_failed_in(home.path(), dir.path(), name, "dangling symlink");
        std::fs::remove_file(&path).expect("remove symlink");

        // A PATH directory that is a symlink to itself cannot be read (ELOOP),
        // even by root, so this does not depend on the test's user.
        let looped = home.path().join("loop");
        std::os::unix::fs::symlink(&looped, &looped).expect("symlink");
        let both = format!("{}:{}", dir.path().display(), looped.display());
        assert_failed_in(home.path(), Path::new(&both), name, "unreadable PATH dir");

        // Installed, but its directory is not on PATH.
        let bin = home.path().join("cargo/bin");
        std::fs::create_dir_all(&bin).expect("create install dir");
        stub(&bin, &m.binary, "echo '{}'");
        assert_failed_in(home.path(), dir.path(), name, "installed off PATH");
    }
}
