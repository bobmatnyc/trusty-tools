//! Unit tests for the `plist_bootstrap` module.
//!
//! Why: Keeping tests in a sibling file rather than inline in
//! `plist_bootstrap.rs` lets the definition file stay under the 500-line
//! production cap (CLAUDE.md / `scripts/check_line_cap.sh`) while retaining
//! full coverage — mirrors the `cli.rs` / `cli_tests.rs` and
//! `install.rs` / `install_tests.rs` splits.
//!
//! What: Covers template filling, the #3527 downgrade-guard decision table,
//! the registered-binary-path parser, and — via [`super::StubLaunchctl`] /
//! [`super::SupervisorTarget`] (#3551) — the full `install_mpm_supervisor_for`
//! write path (plist write, downgrade guard, bootout + bootstrap) without
//! ever spawning a real `launchctl` subprocess or resolving the real home
//! directory.
//!
//! Test: `cargo test -p trusty-installer` runs all tests in this file.

use super::*;

/// Process-wide lock serialising the ONE test below that still mutates a
/// process-global env var (`PATH`, to prove a decoy earlier on it is
/// ignored — see `install_mpm_supervisor_for_candidate_version_ignores_path_shadow`).
/// Every other test in this module uses [`StubLaunchctl`] +
/// [`SupervisorTarget`] instead of env mutation entirely (#3551) and needs
/// no lock. Cfg-gated to `unix` so a non-unix build (where the sole user
/// of this lock, gated behind `write_fake_tm`, doesn't exist) doesn't hit
/// `-D dead_code`.
#[cfg(unix)]
static PATH_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Why: The template must contain the two placeholder tokens so fill_template
/// has something to replace.
/// What: Asserts both `__HOME__` and `__TM_BINARY_PATH__` appear in the raw
/// template string.
/// Test: This is the test.
#[test]
fn template_contains_placeholders() {
    assert!(
        PLIST_TEMPLATE.contains("__HOME__"),
        "template missing __HOME__ placeholder"
    );
    assert!(
        PLIST_TEMPLATE.contains("__TM_BINARY_PATH__"),
        "template missing __TM_BINARY_PATH__ placeholder"
    );
}

/// Why: `fill_template` must replace every occurrence of both tokens.
/// What: Fills with synthetic home + path; asserts neither token survives
/// and both replacement values appear in the result.
/// Test: This is the test.
#[test]
fn fill_template_replaces_all_tokens() {
    let filled = fill_template("/home/testuser", "/usr/local/bin/tm");
    assert!(!filled.contains("__HOME__"), "unfilled __HOME__ token");
    assert!(
        !filled.contains("__TM_BINARY_PATH__"),
        "unfilled __TM_BINARY_PATH__ token"
    );
    assert!(
        !filled.contains("__LOG_DIR__"),
        "unfilled __LOG_DIR__ token"
    );
    assert!(filled.contains("/home/testuser"), "home not in output");
    assert!(
        filled.contains("/usr/local/bin/tm"),
        "tm path not in output"
    );
    // Log paths must contain the substituted home.
    assert!(
        filled.contains("/home/testuser/.trusty-mpm/logs/supervisor.out.log"),
        "stdout log path wrong"
    );
    assert!(
        filled.contains("/home/testuser/.trusty-mpm/logs/supervisor.err.log"),
        "stderr log path wrong"
    );
}

/// Why: the label the installer boots out must be the label the plist declares,
/// or `launchctl` targets a job that does not exist — the #4868 defect, applied
/// to the unit that supervises everything else.
///
/// #4868: this used to check the raw template for the constant, which passed as
/// long as SOMEBODY typed the same string twice. The template now carries a
/// `__PLIST_LABEL__` placeholder, so the assertion moved onto the FILLED output
/// — what actually lands in `~/Library/LaunchAgents` — and additionally pins the
/// constant to the canonical registry both the daemon and `tctl` read.
/// What: asserts the rendered `Label` key carries `PLIST_LABEL`, that
/// `PLIST_LABEL` is the registry's supervisor label, and that no placeholder
/// survives.
/// Test: This is the test.
#[test]
fn label_constant_matches_plist() {
    assert_eq!(
        PLIST_LABEL,
        trusty_common::launchd_labels::MPM_SUPERVISOR,
        "the supervisor label must come from the canonical registry"
    );

    let filled = fill_template("/home/testuser", "/home/testuser/.cargo/bin/tm");
    assert!(
        filled.contains(&format!("<string>{PLIST_LABEL}</string>")),
        "the rendered Label key must carry PLIST_LABEL, got:\n{filled}"
    );
    assert!(
        !filled.contains("__PLIST_LABEL__"),
        "the label placeholder must be substituted, got:\n{filled}"
    );
}

/// Why: `resolve_tm_binary` must return a non-empty path even when `tm` is
/// not installed (fallback path).
/// What: Calls with a synthetic home dir; asserts the result is non-empty.
/// Test: This is the test.
#[test]
fn resolve_tm_binary_fallback() {
    let home = std::path::Path::new("/tmp/fake-home-for-test");
    let p = resolve_tm_binary(home);
    assert!(!p.as_os_str().is_empty());
    // On a system where `tm` is not installed the fallback must not reference `__HOME__`.
    assert!(!p.to_string_lossy().contains("__"), "placeholder in path");
}

/// Why: `launchctl bootstrap gui/<uid>` targets the domain `resolve_uid`
/// names; a wrong UID (or the 501 fallback on a host whose user is not 501)
/// bootstraps into another user's domain or fails.
/// What: Creates a file and asserts `resolve_uid` equals the file's owner,
/// which the kernel sets to the process's effective UID — an oracle
/// independent of the `id -u` call under test.
/// Test: This is the test.
#[cfg(unix)]
#[test]
fn resolve_uid_matches_the_owner_of_a_file_this_process_creates() {
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let probe = dir.path().join("uid-probe");
    std::fs::write(&probe, b"").expect("write probe");
    let owner = std::fs::metadata(&probe).expect("stat probe").uid();
    assert_eq!(resolve_uid(), owner);
}

// ── decide_downgrade (#3527) ─────────────────────────────────────────────

/// Why: `--force` is the explicit operator override; it must always win
/// regardless of the version comparison.
/// What: A strictly-older candidate with `force = true` still proceeds.
/// Test: This is the test.
#[test]
fn decide_downgrade_force_always_proceeds() {
    assert_eq!(
        decide_downgrade(Some("2.0.0"), Some("1.0.0"), true),
        DowngradeDecision::Proceed
    );
}

/// Why: with nothing currently registered (or its version undeterminable),
/// there is nothing to guard against — a fresh install must proceed.
/// What: `current = None` proceeds regardless of the candidate.
/// Test: This is the test.
#[test]
fn decide_downgrade_no_current_proceeds() {
    assert_eq!(
        decide_downgrade(None, Some("0.1.0"), false),
        DowngradeDecision::Proceed
    );
}

/// Why: the core happy path — a strictly newer candidate must always
/// proceed without needing `--force`.
/// What: candidate > current → Proceed.
/// Test: This is the test.
#[test]
fn decide_downgrade_newer_proceeds() {
    assert_eq!(
        decide_downgrade(Some("0.19.27"), Some("0.20.0"), false),
        DowngradeDecision::Proceed
    );
}

/// Why: THE #3527 regression this guard exists for — an older candidate
/// (e.g. a stale GitHub release) must be refused without `--force`.
/// What: candidate < current → Refuse.
/// Test: This is the test.
#[test]
fn decide_downgrade_older_refuses() {
    assert_eq!(
        decide_downgrade(Some("0.19.27"), Some("0.16.0"), false),
        DowngradeDecision::Refuse
    );
}

/// Why: "older-or-equal" per the #3527 spec — a same-version reinstall
/// must also be refused (no-op re-bootstrap is not worth a live daemon
/// bootout/bootstrap cycle).
/// What: candidate == current → Refuse.
/// Test: This is the test.
#[test]
fn decide_downgrade_equal_refuses() {
    assert_eq!(
        decide_downgrade(Some("0.19.27"), Some("0.19.27"), false),
        DowngradeDecision::Refuse
    );
}

/// Why: an unparseable version string means we cannot PROVE a downgrade;
/// failing open avoids blocking a legitimate install on a version-string
/// quirk. Also covers a leading `v` prefix being stripped correctly.
/// What: unparseable current/candidate → Proceed; `v`-prefixed versions
/// parse and compare normally.
/// Test: This is the test.
#[test]
fn decide_downgrade_unparseable_proceeds() {
    assert_eq!(
        decide_downgrade(Some("not-a-version"), Some("0.1.0"), false),
        DowngradeDecision::Proceed
    );
    assert_eq!(
        decide_downgrade(Some("0.1.0"), Some("not-a-version"), false),
        DowngradeDecision::Proceed
    );
    // `v`-prefixed versions must still compare correctly (not treated as
    // unparseable).
    assert_eq!(
        decide_downgrade(Some("v0.19.27"), Some("v0.16.0"), false),
        DowngradeDecision::Refuse
    );
}

// ── extract_program_path (#3527) ─────────────────────────────────────────

/// Why: the downgrade guard parses the EXISTING on-disk plist to find which
/// binary is currently registered; pin the happy path against a real
/// filled template.
/// What: fills the template with a synthetic path and asserts the parser
/// recovers it exactly.
/// Test: This is the test.
#[test]
fn extract_program_path_finds_binary() {
    let filled = fill_template("/home/testuser", "/home/testuser/.local/bin/tm");
    assert_eq!(
        extract_program_path(&filled),
        Some("/home/testuser/.local/bin/tm".to_owned())
    );
}

/// Why: a plist missing the `ProgramArguments` key (malformed / unexpected
/// content) must not panic — the guard should just skip the comparison.
/// What: asserts `None` on XML without the key.
/// Test: This is the test.
#[test]
fn extract_program_path_missing_key_is_none() {
    assert_eq!(extract_program_path("<plist><dict></dict></plist>"), None);
}

// ── SupervisorTarget / LaunchctlPort injection (#3551) ───────────────────

/// THE #3551 regression, proven causally rather than by absence of a
/// crash: construct a target whose `domain` is a synthetic string that
/// provably differs from the real `gui/<uid>` domain
/// [`SupervisorTarget::production`] would have resolved, and assert every
/// `launchctl` call the stub recorded carries the INJECTED domain, never
/// the real one. Before #3551, `resolve_uid()`/`gui/<uid>` was hardcoded
/// inside the bootstrap function itself — no parameter could have changed
/// it, so a test asserting this would have failed (or, run for real,
/// would have bootstrapped into the real domain).
/// What: builds a `StubLaunchctl` + synthetic-domain `SupervisorTarget`,
/// calls `install_mpm_supervisor_for`, and asserts the stub's recorded
/// calls all reference the synthetic domain and none reference the real
/// `gui/<real uid>` domain.
/// Test: This is the test.
#[test]
fn install_mpm_supervisor_for_targets_injected_domain_not_real_uid() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let stub = StubLaunchctl::new();
    let real_domain = format!("gui/{}", resolve_uid());
    let synthetic_domain = "gui/999999-isolated-test-domain".to_owned();
    assert_ne!(
        synthetic_domain, real_domain,
        "precondition: the synthetic test domain must differ from the real live domain"
    );
    let target = SupervisorTarget {
        home: tmp.path().to_owned(),
        domain: synthetic_domain.clone(),
        launchctl: &stub,
    };
    let tm_path = tmp.path().join("local-bin").join("tm");

    let result = install_mpm_supervisor_for(&target, false, &tm_path);

    assert!(result.is_ok(), "expected Ok, got {result:?}");
    let calls = stub.calls();
    assert!(
        !calls.is_empty(),
        "expected bootout + bootstrap calls to be recorded"
    );
    assert!(
        calls.iter().all(|c| c.contains(&synthetic_domain)),
        "every launchctl call must target the INJECTED synthetic domain: {calls:?}"
    );
    assert!(
        !calls.iter().any(|c| c.contains(&real_domain)),
        "no launchctl call may reference the real live domain: {calls:?}"
    );
}

// ── install_mpm_supervisor_for end-to-end (#3551, fully sandboxed) ──────

/// Why: the full write path (plist write, downgrade guard, bootout +
/// bootstrap) must be exercisable WITHOUT ever spawning the real
/// `launchctl` binary or resolving the real home directory — the whole
/// point of the #3551 injected-parameter seam. Unlike the old
/// `HOME_OVERRIDE_ENV` / `SKIP_LAUNCHCTL_ENV` pair, there is no way to
/// set only one of `home` / `launchctl` here: [`SupervisorTarget`] is one
/// value.
/// What: builds a `StubLaunchctl` + tempdir `SupervisorTarget`, calls
/// `install_mpm_supervisor_for(&target, false, tm_path)`, and asserts it
/// succeeds, the plist landed under the temp home, and the stub recorded
/// exactly a bootout-then-bootstrap sequence (never a real subprocess —
/// there is no code path in `StubLaunchctl` that could spawn one).
/// `tm_path` is a synthetic, non-existent path (#3554: no longer
/// re-derived via `which tm`, so it need not exist for this write-path
/// test — no existing plist means the downgrade guard's version probe is
/// never reached).
/// Test: This is the test.
#[test]
fn install_mpm_supervisor_for_writes_plist_and_never_touches_real_launchctl() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let stub = StubLaunchctl::new();
    let target = SupervisorTarget {
        home: tmp.path().to_owned(),
        domain: "gui/999999-isolated-test-domain".to_owned(),
        launchctl: &stub,
    };
    let tm_path = tmp.path().join("local-bin").join("tm");

    let result = install_mpm_supervisor_for(&target, false, &tm_path);

    assert!(result.is_ok(), "expected Ok, got {result:?}");
    let plist_path = tmp
        .path()
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{PLIST_LABEL}.plist"));
    assert!(
        plist_path.exists(),
        "plist should have been written under the overridden home"
    );
    let calls = stub.calls();
    assert_eq!(
        calls.len(),
        2,
        "expected exactly bootout + bootstrap: {calls:?}"
    );
    assert!(calls[0].starts_with("bootout "), "calls: {calls:?}");
    assert!(calls[1].starts_with("bootstrap "), "calls: {calls:?}");
}

/// Why: #11821 — the supervisor's log dir follows the configured config dir,
/// and the plist must name the directory the installer creates.
/// What: an `install.toml` moves `config_dir`; the log dir is created there,
/// not under home, and both plist log paths point into it.
/// Test: itself.
#[test]
fn install_mpm_supervisor_for_logs_under_the_configured_config_dir() {
    use trusty_common::install_paths::{write_install_file, InstallFile, MPM_DIR_NAME};
    let tmp = tempfile::tempdir().expect("tempdir");
    let config_dir = tmp.path().join("cfg");
    let values = InstallFile {
        config_dir: Some(config_dir.clone()),
        ..InstallFile::default()
    };
    write_install_file(tmp.path(), &values).expect("write install.toml");
    let stub = StubLaunchctl::new();
    let target = SupervisorTarget {
        home: tmp.path().to_owned(),
        domain: "gui/999999-isolated-test-domain".to_owned(),
        launchctl: &stub,
    };

    let result = install_mpm_supervisor_for(&target, false, &tmp.path().join("tm"));

    assert!(result.is_ok(), "expected Ok, got {result:?}");
    let log_dir = config_dir.join(MPM_DIR_NAME).join("logs");
    assert!(
        log_dir.is_dir(),
        "log dir not created at {}",
        log_dir.display()
    );
    assert!(
        !tmp.path().join(MPM_DIR_NAME).exists(),
        "nothing may be created under home's default tm dir"
    );
    let plist = std::fs::read_to_string(
        tmp.path()
            .join("Library")
            .join("LaunchAgents")
            .join(format!("{PLIST_LABEL}.plist")),
    )
    .expect("plist written");
    for name in ["supervisor.out.log", "supervisor.err.log"] {
        let want = log_dir.join(name);
        assert!(
            plist.contains(&*want.to_string_lossy()),
            "plist must log to {}: {plist}",
            want.display()
        );
    }
}

/// Why: #11821 — a broken `install.toml` must fail the install closed, not
/// put the supervisor's logs under home.
/// What: an unparseable `install.toml` makes the install an `Err` that names
/// the config dir, with no plist, no log dir and no launchctl call.
/// Test: itself.
#[test]
fn install_mpm_supervisor_for_fails_closed_on_a_broken_install_file() {
    use trusty_common::install_paths::{install_file_path, MPM_DIR_NAME};
    let tmp = tempfile::tempdir().expect("tempdir");
    let file = install_file_path(tmp.path());
    std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
    std::fs::write(&file, "bogus = 1\n").expect("write install.toml");
    let stub = StubLaunchctl::new();
    let target = SupervisorTarget {
        home: tmp.path().to_owned(),
        domain: "gui/999999-isolated-test-domain".to_owned(),
        launchctl: &stub,
    };

    let result = install_mpm_supervisor_for(&target, false, &tmp.path().join("tm"));

    let err = result.expect_err("a broken install.toml must fail closed");
    assert!(
        format!("{err:#}").contains("config dir"),
        "error must name the config dir: {err:#}"
    );
    assert!(!tmp.path().join(MPM_DIR_NAME).exists(), "no log dir");
    assert!(!tmp.path().join("Library").exists(), "no plist");
    assert!(
        stub.calls().is_empty(),
        "no launchctl call: {:?}",
        stub.calls()
    );
}

/// Why: when a plist is ALREADY registered but its `ProgramArguments`
/// binary no longer exists (so its `--version` cannot be probed), there is
/// no PROVABLE downgrade — the guard must fail open rather than block a
/// legitimate install on an unprobeable predecessor. Seeding the existing
/// plist by hand (rather than depending on whatever `tm` happens to be on
/// the test machine's PATH) keeps this hermetic and deterministic
/// regardless of the host environment.
/// What: writes a plist whose `ProgramArguments[0]` points at a
/// guaranteed-nonexistent path, then calls
/// `install_mpm_supervisor_for(&target, false, tm_path)` with a
/// likewise-nonexistent `tm_path`; asserts it proceeds (`Ok`).
/// Test: This is the test.
#[test]
fn install_mpm_supervisor_for_proceeds_when_existing_binary_unprobeable() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let stub = StubLaunchctl::new();

    // Seed an existing plist by hand, pointing at a binary that cannot
    // possibly exist, so `installed_version` deterministically returns
    // `None` for the "current" side of the comparison.
    let agents_dir = tmp.path().join("Library").join("LaunchAgents");
    std::fs::create_dir_all(&agents_dir).expect("create LaunchAgents dir");
    let plist_path = agents_dir.join(format!("{PLIST_LABEL}.plist"));
    let seeded = fill_template(
        &tmp.path().to_string_lossy(),
        "/nonexistent/fake-tm-binary-for-test-xyz",
    );
    std::fs::write(&plist_path, seeded).expect("seed plist");

    let target = SupervisorTarget {
        home: tmp.path().to_owned(),
        domain: "gui/999999-isolated-test-domain".to_owned(),
        launchctl: &stub,
    };
    let candidate_path = tmp.path().join("nonexistent-candidate-tm");
    let result = install_mpm_supervisor_for(&target, false, &candidate_path);

    assert!(
        result.is_ok(),
        "an unprobeable existing binary must not block the install: {result:?}"
    );
}

/// THE #3527 downgrade guard, exercised at the `install_mpm_supervisor_for`
/// level with a fully isolated target: a registered, PROBEABLE binary
/// newer than the candidate must REFUSE without `--force`, and — because
/// the refusal happens before the plist is (re)written — `launchctl` must
/// never be called at all.
/// What: seeds an existing plist referencing a real, probeable fake
/// binary at 0.20.0; calls with a candidate at 0.19.0 (older); asserts
/// `Err` and that the stub recorded zero calls.
/// Test: This is the test.
#[test]
#[cfg(unix)]
fn install_mpm_supervisor_for_refuses_downgrade_without_force() {
    let _guard = PATH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let stub = StubLaunchctl::new();

    let registered_bin = tmp.path().join("registered-tm");
    write_fake_tm(&registered_bin, "trusty-mpm 0.20.0");
    let agents_dir = tmp.path().join("Library").join("LaunchAgents");
    std::fs::create_dir_all(&agents_dir).expect("create LaunchAgents dir");
    let plist_path = agents_dir.join(format!("{PLIST_LABEL}.plist"));
    let seeded = fill_template(
        &tmp.path().to_string_lossy(),
        registered_bin.to_str().expect("utf8 path"),
    );
    std::fs::write(&plist_path, seeded).expect("seed plist");

    let target = SupervisorTarget {
        home: tmp.path().to_owned(),
        domain: "gui/999999-isolated-test-domain".to_owned(),
        launchctl: &stub,
    };
    let candidate_bin = tmp.path().join("local-bin").join("tm");
    write_fake_tm(&candidate_bin, "trusty-mpm 0.19.0");

    let result = install_mpm_supervisor_for(&target, false, &candidate_bin);

    assert!(
        result.is_err(),
        "an older candidate must be refused without --force"
    );
    assert!(
        stub.calls().is_empty(),
        "launchctl must never be called when the downgrade guard refuses: {:?}",
        stub.calls()
    );
}

/// Why: a genuine `launchctl bootstrap` failure (e.g. a malformed plist,
/// or launchd rejecting the label) must surface as an `Err`, not a
/// swallowed success — `install.rs` depends on this `Err` to fail the install
/// (#8415) rather than silently reporting the supervisor as bootstrapped.
/// What: a `StubLaunchctl` configured with `fail_bootstrap` returns the
/// given error string from `bootstrap`; asserts `install_mpm_supervisor_for`
/// propagates it.
/// Test: This is the test.
#[test]
fn install_mpm_supervisor_for_surfaces_bootstrap_failure() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let stub = StubLaunchctl {
        fail_bootstrap: Some("Load failed: 5: Input/output error".to_owned()),
        ..StubLaunchctl::new()
    };
    let target = SupervisorTarget {
        home: tmp.path().to_owned(),
        domain: "gui/999999-isolated-test-domain".to_owned(),
        launchctl: &stub,
    };
    let tm_path = tmp.path().join("local-bin").join("tm");

    let result = install_mpm_supervisor_for(&target, false, &tm_path);

    let err = result.expect_err("bootstrap failure must surface as Err");
    assert!(
        err.to_string().contains("Input/output error"),
        "error must carry the underlying launchctl stderr: {err}"
    );
}

/// Write a minimal executable shell script at `path` that echoes
/// `version_line` on `--version` and exits 0 — a real, probeable binary
/// (unlike the "unprobeable" tests above, which deliberately point at
/// nonexistent paths).
// #3782: written from a child process so no sibling fork inherits a writable
// fd to it (ETXTBSY on the later exec).
#[cfg(unix)]
fn write_fake_tm(path: &std::path::Path, version_line: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("mkdir fake tm parent");
    }
    crate::commands::test_support::write_exec_script(
        path,
        &format!("#!/bin/sh\necho '{version_line}'\nexit 0\n"),
    );
}

/// THE #3554 regression, at the `install_mpm_supervisor_for` level: the
/// CANDIDATE-version comparison must come from the passed `tm_path` —
/// never re-derived via a `which tm` PATH lookup — even when a decoy
/// `tm` sits EARLIER on `$PATH` than the real candidate.
///
/// Proven causally, not just by absence of a crash: the registered
/// ("current") version (0.19.27) sits strictly BETWEEN the decoy's
/// version (0.19.20) and the real candidate's version (0.19.29). If this
/// function regressed to re-resolve the candidate via PATH (finding the
/// OLDER decoy), [`decide_downgrade`] would REFUSE (0.19.20 <=
/// 0.19.27) — exactly the #3554 symptom ("registered version is not
/// older than the candidate version"). Using the real, passed `tm_path`
/// (0.19.29, strictly newer) it must PROCEED and write a plist
/// referencing `tm_path`, not the decoy.
#[test]
#[cfg(unix)]
fn install_mpm_supervisor_for_candidate_version_ignores_path_shadow() {
    let _guard = PATH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let stub = StubLaunchctl::new();

    // Registered ("current") binary — a real, probeable fake binary at
    // 0.19.27, referenced by a hand-seeded existing plist.
    let registered_bin = tmp.path().join("registered-tm");
    write_fake_tm(&registered_bin, "trusty-mpm 0.19.27");
    let agents_dir = tmp.path().join("Library").join("LaunchAgents");
    std::fs::create_dir_all(&agents_dir).expect("create LaunchAgents dir");
    let plist_path = agents_dir.join(format!("{PLIST_LABEL}.plist"));
    let seeded = fill_template(
        &tmp.path().to_string_lossy(),
        registered_bin.to_str().expect("utf8 path"),
    );
    std::fs::write(&plist_path, seeded).expect("seed plist");

    // Decoy binary EARLIER on $PATH — OLDER than the registered version.
    let decoy_dir = tmp.path().join("decoy-early-path");
    write_fake_tm(&decoy_dir.join("tm"), "trusty-mpm 0.19.20");
    let prev_path = std::env::var("PATH").unwrap_or_default();
    std::env::set_var("PATH", format!("{}:{prev_path}", decoy_dir.display()));

    // The REAL just-installed candidate — NEWER than registered — at a
    // path that is NOT first on $PATH (mirrors #3554: `~/.local/bin`
    // shadowed by an earlier `~/.cargo/bin`).
    let candidate_bin = tmp.path().join("local-bin").join("tm");
    write_fake_tm(&candidate_bin, "trusty-mpm 0.19.29");

    let target = SupervisorTarget {
        home: tmp.path().to_owned(),
        domain: "gui/999999-isolated-test-domain".to_owned(),
        launchctl: &stub,
    };
    let result = install_mpm_supervisor_for(&target, false, &candidate_bin);

    std::env::set_var("PATH", prev_path);

    assert!(
        result.is_ok(),
        "must proceed using the passed candidate (0.19.29 > registered 0.19.27); \
             a failure here means the candidate was re-resolved via the PATH-shadowed \
             decoy (0.19.20 <= 0.19.27, which would refuse): {result:?}"
    );
    let written = std::fs::read_to_string(&plist_path).expect("read written plist");
    assert_eq!(
        extract_program_path(&written).as_deref(),
        Some(candidate_bin.to_str().expect("utf8 path")),
        "the written plist must reference the passed tm_path, never a PATH-resolved one"
    );
}

// ── #6288: the supervisor binds nothing ────────────────────────────────

/// REGRESSION (#6288): the supervisor publishes its metrics to
/// `~/.trusty-mpm/supervisor-metrics.json` and binds no listener, so the plist
/// must seed no bind address.
///
/// Why this replaces `supervisor_port_matches_the_plist_template` rather than
/// deleting it: that test pinned `SUPERVISOR_METRICS_PORT` against the
/// template so the #4470 foreign-port guard could not drift onto a port
/// nothing bound. The guard is gone because the bind is gone — but a future
/// edit that puts `TRUSTY_MPM_SUPERVISOR_ADDR` back into the template would
/// silently restore the collision hazard with no guard left to catch it. This
/// asserts the absence, so that edit fails here.
/// What: asserts the rendered template carries no `TRUSTY_MPM_SUPERVISOR_ADDR`
/// key and no `127.0.0.1:` literal.
/// Test: This is the test.
#[test]
fn supervisor_plist_binds_no_port() {
    assert!(
        !PLIST_TEMPLATE.contains("TRUSTY_MPM_SUPERVISOR_ADDR"),
        "the supervisor binds no listener since #6288; a bind address in \
         PLIST_TEMPLATE would reintroduce the #4470 collision hazard with no \
         port guard left to catch it"
    );
    assert!(
        !PLIST_TEMPLATE.contains("127.0.0.1:"),
        "PLIST_TEMPLATE must seed no loopback bind address: {PLIST_TEMPLATE}"
    );
}

/// PIN (#12468): the plist a fresh install writes passes no `--addr`.
///
/// Why: this supervisor plist is the only LaunchAgent `tctl install` writes for
/// trusty-mpm. The `tm doctor` row `launchd_addr_flag` is red for a plist that
/// passes the deprecated `--addr` (#12267), so a template that gained it would
/// ship a red row on every fresh install. This is the writer half; the doctor
/// row half is trusty-mpm's
/// `a_fresh_install_leaves_the_row_green_and_writes_no_addr`.
/// What: asserts neither `PLIST_TEMPLATE` nor the filled template contains
/// `--addr`.
/// Test: `supervisor_plist_template_passes_no_addr`.
#[test]
fn supervisor_plist_template_passes_no_addr() {
    assert!(
        !PLIST_TEMPLATE.contains("--addr"),
        "PLIST_TEMPLATE must pass no --addr: {PLIST_TEMPLATE}"
    );
    let filled = fill_template("/Users/someone", "/usr/local/bin/tm");
    assert!(
        !filled.contains("--addr"),
        "the filled supervisor plist must pass no --addr: {filled}"
    );
}

// ── #8415: the supervisor's launchd scheduling class ───────────────────

/// The `ProcessType` value a filled plist declares, or `None`.
fn process_type(xml: &str) -> Option<&str> {
    let rest = &xml[xml.find("<key>ProcessType</key>")?..];
    let start = rest.find("<string>")? + "<string>".len();
    Some(&rest[start..start + rest[start..].find("</string>")?])
}

/// REGRESSION (#8415): the supervisor auto-resumes tmux servers, and launchd's
/// `Background` class is inherited by every child — tmux, the PM sessions and
/// their `cargo` gates ran at Darwin priority 4.
/// What: asserts the filled plist declares `ProcessType` `Interactive`.
/// Test: This is the test.
#[test]
fn supervisor_plist_runs_interactive_not_background() {
    let filled = fill_template("/Users/testuser", "/usr/local/bin/tm");
    assert_eq!(process_type(&filled), Some("Interactive"), "{filled}");
}

/// REGRESSION (#8415): an existing install whose plist still says
/// `Background` is rewritten on upgrade, in the production shape: the plist
/// registers the SAME path `install_one` just overwrote, so the "registered"
/// and candidate versions are one binary read twice. The guard used to call
/// that an equal-version reinstall and refuse, keeping `Background`.
/// What: a real fake `tm` at `tm_path` (1.7.1), a stale plist registered at
/// that path, one install; asserts the plist now declares `Interactive`.
/// Test: This is the test.
#[test]
#[cfg(unix)]
fn install_mpm_supervisor_for_rewrites_a_background_plist() {
    let _guard = PATH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let stub = StubLaunchctl::new();
    let tm_path = tmp.path().join(".cargo").join("bin").join("tm");
    write_fake_tm(&tm_path, "trusty-mpm 1.7.1");
    let agents_dir = tmp.path().join("Library").join("LaunchAgents");
    std::fs::create_dir_all(&agents_dir).expect("create LaunchAgents dir");
    let plist_path = agents_dir.join(format!("{PLIST_LABEL}.plist"));
    let stale = fill_template(&tmp.path().to_string_lossy(), &tm_path.to_string_lossy()).replace(
        "<string>Interactive</string>",
        "<string>Background</string>",
    );
    assert_eq!(process_type(&stale), Some("Background"), "fixture: {stale}");
    std::fs::write(&plist_path, stale).expect("seed stale plist");
    let target = SupervisorTarget {
        home: tmp.path().to_owned(),
        domain: "gui/999999-isolated-test-domain".to_owned(),
        launchctl: &stub,
    };

    let verdict =
        classify_supervisor_bootstrap(install_mpm_supervisor_for(&target, false, &tm_path));

    assert_eq!(verdict, SupervisorBootstrapVerdict::Installed);
    let written = std::fs::read_to_string(&plist_path).expect("read rewritten plist");
    assert_eq!(process_type(&written), Some("Interactive"), "{written}");
    assert_eq!(
        stub.calls().len(),
        2,
        "bootout + bootstrap: {:?}",
        stub.calls()
    );
}

/// REGRESSION (#8415, fail-open): a plist that could not be written, or a job
/// launchd would not reload, leaves the old `Background` job running. That
/// must fail the install, never print as a non-fatal warning beside exit 0.
/// What: drives both failure arms through `install_mpm_supervisor_for` — a
/// `LaunchAgents` path occupied by a file (write fails) and a stub whose
/// `bootstrap` errors (reload fails) — and asserts each classifies `Failed`.
/// Test: This is the test.
#[test]
fn classify_supervisor_bootstrap_fails_the_install_on_reload_error() {
    // Arm 1: the plist write fails.
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(tmp.path().join("Library")).expect("create Library");
    std::fs::write(tmp.path().join("Library").join("LaunchAgents"), "a file")
        .expect("occupy LaunchAgents with a file");
    let stub = StubLaunchctl::new();
    let target = SupervisorTarget {
        home: tmp.path().to_owned(),
        domain: "gui/999999-isolated-test-domain".to_owned(),
        launchctl: &stub,
    };
    let write_failed = classify_supervisor_bootstrap(install_mpm_supervisor_for(
        &target,
        false,
        &tmp.path().join("tm"),
    ));
    assert!(write_failed.is_failure(), "write failure: {write_failed:?}");
    assert!(
        stub.calls().is_empty(),
        "nothing to reload: {:?}",
        stub.calls()
    );

    // Arm 2: the plist is written but launchd refuses to reload it.
    let tmp = tempfile::tempdir().expect("tempdir");
    let stub = StubLaunchctl {
        fail_bootstrap: Some("Load failed: 5: Input/output error".to_owned()),
        ..StubLaunchctl::new()
    };
    let target = SupervisorTarget {
        home: tmp.path().to_owned(),
        domain: "gui/999999-isolated-test-domain".to_owned(),
        launchctl: &stub,
    };
    let reload_failed = classify_supervisor_bootstrap(install_mpm_supervisor_for(
        &target,
        false,
        &tmp.path().join("tm"),
    ));
    assert!(
        reload_failed.is_failure(),
        "reload failure: {reload_failed:?}"
    );
    assert!(
        reload_failed.note().contains("Input/output error"),
        "the note must carry launchctl's stderr: {}",
        reload_failed.note()
    );
}

/// #8415: the downgrade guard's refusal is a deliberate no-op, so it stays
/// informational; a successful bootstrap is not a failure either.
/// What: classifies a `DowngradeRefused` error and an `Ok(())`.
/// Test: This is the test.
#[test]
fn classify_supervisor_bootstrap_keeps_refusal_informational() {
    let refused = classify_supervisor_bootstrap(Err(DowngradeRefused {
        current: "1.7.1".to_owned(),
        candidate: "1.7.0".to_owned(),
    }
    .into()));
    assert!(
        matches!(refused, SupervisorBootstrapVerdict::Refused(_)),
        "{refused:?}"
    );
    assert!(!refused.is_failure());
    assert_eq!(
        classify_supervisor_bootstrap(Ok(())),
        SupervisorBootstrapVerdict::Installed
    );
}

/// #8415: on a platform without launchd the install must not claim a
/// bootstrap, and must not fail either.
/// Test: This is the test.
#[test]
fn skipped_supervisor_bootstrap_claims_no_bootstrap() {
    let skipped = SupervisorBootstrapVerdict::Skipped("launchd is macOS-only".to_owned());
    assert!(!skipped.is_failure());
    assert!(
        !skipped.note().contains("bootstrapped"),
        "{}",
        skipped.note()
    );
    assert!(skipped.note().contains("skipped"), "{}", skipped.note());
    if !cfg!(target_os = "macos") {
        let v = supervisor_bootstrap_verdict(false, std::path::Path::new("/nonexistent/tm"));
        assert!(matches!(v, SupervisorBootstrapVerdict::Skipped(_)), "{v:?}");
    }
}

/// #8415: the rewrite decision, over every branch.
/// Test: This is the test.
#[test]
fn decide_supervisor_rewrite_table() {
    let base = RewriteInputs {
        existing: "stale",
        registered_template: "fresh",
        registered_is_candidate: false,
        current: Some("1.7.1"),
        candidate: Some("1.7.1"),
        force: false,
    };
    let proceed = DowngradeDecision::Proceed;
    let refuse = DowngradeDecision::Refuse;
    let cases = [
        (
            "same path, equal version, fresh plist",
            RewriteInputs {
                registered_is_candidate: true,
                existing: "fresh",
                ..base
            },
            proceed,
        ),
        ("equal version, other path, stale plist", base, proceed),
        (
            "equal version, other path, fresh plist",
            RewriteInputs {
                existing: "fresh",
                ..base
            },
            refuse,
        ),
        (
            "newer candidate",
            RewriteInputs {
                candidate: Some("1.8.0"),
                ..base
            },
            proceed,
        ),
        (
            "true downgrade, stale plist",
            RewriteInputs {
                candidate: Some("1.7.0"),
                ..base
            },
            refuse,
        ),
        (
            "true downgrade, forced",
            RewriteInputs {
                candidate: Some("1.7.0"),
                force: true,
                ..base
            },
            proceed,
        ),
    ];
    for (name, inputs, want) in cases {
        assert_eq!(decide_supervisor_rewrite(&inputs), want, "{name}");
    }
}

/// Seed `<home>/Library/LaunchAgents/<label>.plist` and return its path.
#[cfg(unix)]
fn seed_plist(home: &std::path::Path, content: &str) -> std::path::PathBuf {
    let agents_dir = home.join("Library").join("LaunchAgents");
    std::fs::create_dir_all(&agents_dir).expect("create LaunchAgents dir");
    let plist_path = agents_dir.join(format!("{PLIST_LABEL}.plist"));
    std::fs::write(&plist_path, content).expect("seed plist");
    plist_path
}

/// REGRESSION (#8415 review round 2, #3527): an equal-version install of a
/// DIFFERENT binary over a plist that is already current is refused — it
/// would only boot out the live supervisor.
/// Test: This is the test.
#[test]
#[cfg(unix)]
fn equal_version_other_path_fresh_plist_is_refused() {
    let _guard = PATH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let stub = StubLaunchctl::new();
    let registered = tmp.path().join("registered").join("tm");
    write_fake_tm(&registered, "trusty-mpm 1.7.1");
    let candidate = tmp.path().join("candidate").join("tm");
    write_fake_tm(&candidate, "trusty-mpm 1.7.1");
    let fresh = fill_template(&tmp.path().to_string_lossy(), &registered.to_string_lossy());
    let plist_path = seed_plist(tmp.path(), &fresh);
    let target = SupervisorTarget {
        home: tmp.path().to_owned(),
        domain: "gui/999999-isolated-test-domain".to_owned(),
        launchctl: &stub,
    };

    let verdict =
        classify_supervisor_bootstrap(install_mpm_supervisor_for(&target, false, &candidate));

    assert!(
        matches!(verdict, SupervisorBootstrapVerdict::Refused(_)),
        "{verdict:?}"
    );
    assert!(stub.calls().is_empty(), "{:?}", stub.calls());
    assert_eq!(std::fs::read_to_string(&plist_path).expect("read"), fresh);
    assert!(
        !backup_path(&plist_path).exists(),
        "nothing replaced, nothing backed up"
    );
}

/// REGRESSION (#8415): an equal-version install of a different binary over a
/// STALE (`Background`) plist rewrites it, keeping the old one as `.bak`.
/// Test: This is the test.
#[test]
#[cfg(unix)]
fn equal_version_other_path_stale_plist_is_rewritten_with_a_backup() {
    let _guard = PATH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let stub = StubLaunchctl::new();
    let registered = tmp.path().join("registered").join("tm");
    write_fake_tm(&registered, "trusty-mpm 1.7.1");
    let candidate = tmp.path().join("candidate").join("tm");
    write_fake_tm(&candidate, "trusty-mpm 1.7.1");
    let stale = fill_template(&tmp.path().to_string_lossy(), &registered.to_string_lossy())
        .replace(
            "<string>Interactive</string>",
            "<string>Background</string>",
        );
    let plist_path = seed_plist(tmp.path(), &stale);
    let target = SupervisorTarget {
        home: tmp.path().to_owned(),
        domain: "gui/999999-isolated-test-domain".to_owned(),
        launchctl: &stub,
    };

    let verdict =
        classify_supervisor_bootstrap(install_mpm_supervisor_for(&target, false, &candidate));

    assert_eq!(verdict, SupervisorBootstrapVerdict::Installed);
    let written = std::fs::read_to_string(&plist_path).expect("read");
    assert_eq!(process_type(&written), Some("Interactive"), "{written}");
    assert_eq!(
        std::fs::read_to_string(backup_path(&plist_path)).expect("read .bak"),
        stale
    );
}

/// #8415: `same_binary` is what lets an in-place upgrade through. Same path,
/// identical (fresh) plist, equal version — without it this would refuse.
/// Test: This is the test.
#[test]
#[cfg(unix)]
fn same_path_identical_plist_equal_version_proceeds() {
    let _guard = PATH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let stub = StubLaunchctl::new();
    let tm_path = tmp.path().join(".cargo").join("bin").join("tm");
    write_fake_tm(&tm_path, "trusty-mpm 1.7.1");
    let fresh = fill_template(&tmp.path().to_string_lossy(), &tm_path.to_string_lossy());
    let plist_path = seed_plist(tmp.path(), &fresh);
    let target = SupervisorTarget {
        home: tmp.path().to_owned(),
        domain: "gui/999999-isolated-test-domain".to_owned(),
        launchctl: &stub,
    };

    let verdict =
        classify_supervisor_bootstrap(install_mpm_supervisor_for(&target, false, &tm_path));

    assert_eq!(verdict, SupervisorBootstrapVerdict::Installed);
    assert_eq!(stub.calls().len(), 2, "{:?}", stub.calls());
    assert!(
        !backup_path(&plist_path).exists(),
        "an identical plist needs no backup"
    );
}

/// REGRESSION (#8415): a true downgrade — a DIFFERENT registered binary that
/// is newer — is still refused, even though the plist on disk is stale, and
/// the plist is left untouched.
/// Test: This is the test.
#[test]
#[cfg(unix)]
fn install_mpm_supervisor_for_refuses_a_true_downgrade_with_a_stale_plist() {
    let _guard = PATH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let stub = StubLaunchctl::new();
    let registered = tmp.path().join("registered").join("tm");
    write_fake_tm(&registered, "trusty-mpm 1.8.0");
    let candidate = tmp.path().join("candidate").join("tm");
    write_fake_tm(&candidate, "trusty-mpm 1.7.1");
    let agents_dir = tmp.path().join("Library").join("LaunchAgents");
    std::fs::create_dir_all(&agents_dir).expect("create LaunchAgents dir");
    let plist_path = agents_dir.join(format!("{PLIST_LABEL}.plist"));
    let stale = fill_template(&tmp.path().to_string_lossy(), &registered.to_string_lossy())
        .replace(
            "<string>Interactive</string>",
            "<string>Background</string>",
        );
    std::fs::write(&plist_path, &stale).expect("seed stale plist");
    let target = SupervisorTarget {
        home: tmp.path().to_owned(),
        domain: "gui/999999-isolated-test-domain".to_owned(),
        launchctl: &stub,
    };

    let verdict =
        classify_supervisor_bootstrap(install_mpm_supervisor_for(&target, false, &candidate));

    assert!(
        matches!(verdict, SupervisorBootstrapVerdict::Refused(_)),
        "{verdict:?}"
    );
    assert!(stub.calls().is_empty(), "{:?}", stub.calls());
    assert_eq!(std::fs::read_to_string(&plist_path).expect("read"), stale);
}
