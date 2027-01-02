//! Tests for `auto_setup` (G0b). Every path is a temp dir; `cargo` is a fake
//! shell script, so no real `~/.cargo`, `~/.claude*` or `~/.trusty*` is read.

use super::*;
use std::os::unix::fs::PermissionsExt;

/// A temp layout: cargo bin dir, config dir, install cwd.
fn env_in(tmp: &Path, cargo: Option<PathBuf>) -> Env {
    let cargo_bin = tmp.join("cargo-home/bin");
    std::fs::create_dir_all(&cargo_bin).unwrap();
    let install_cwd = tmp.join("cwd");
    std::fs::create_dir_all(&install_cwd).unwrap();
    Env {
        cargo_home: tmp.join("cargo-home"),
        install_timeout: Duration::from_secs(60),
        cargo_bin,
        cargo,
        config_dir: tmp.join("claude-config"),
        install_cwd,
        tctl: None,
        cargo_install: CargoInstall::Allowed,
        // #14847: these tests opt in; the 14847 tests turn it off.
        register_opt_in: true,
    }
}

/// A fake cargo: `install trusty-browser` creates the binary; any other crate
/// exits 101, as an unpublished crate does. It records each call.
fn fake_cargo(tmp: &Path) -> PathBuf {
    let path = tmp.join("fake-cargo");
    let bin = tmp.join("cargo-home/bin");
    let log = tmp.join("cargo.log");
    let script = format!(
        "#!/bin/sh\necho \"$@ cwd=$(pwd)\" >> '{log}'\n\
         if [ \"$2\" = trusty-browser ]; then printf '#!/bin/sh\\n' > '{bin}/trusty-browser-mcp'; \
         chmod +x '{bin}/trusty-browser-mcp'; exit 0; fi\nexit 101\n",
        log = log.display(),
        bin = bin.display()
    );
    // #12173: a write fd a sibling test's fork inherits made exec ETXTBSY.
    trusty_common::exec_stub::write_executable(&path, script).unwrap();
    path
}

/// Put both binaries in place without cargo.
fn place_bins(env: &Env) {
    for s in SERVERS {
        std::fs::write(env.cargo_bin.join(s.bin), "#!/bin/sh\n").unwrap();
    }
}

#[test]
fn fake_cargo_install_then_register() {
    let tmp = tempfile::tempdir().unwrap();
    let cargo = fake_cargo(tmp.path());
    let env = env_in(tmp.path(), Some(cargo));
    let out = ensure(&env);
    assert_eq!(out[0].install, Install::Installed);
    assert_eq!(out[0].register, Register::Added);
    let got = mcp_config::get_server(&env.config_dir, "trusty-browser-mcp")
        .unwrap()
        .unwrap();
    let want = env.cargo_bin.join("trusty-browser-mcp");
    assert_eq!(got["command"], want.to_string_lossy().as_ref());
    assert!(want.is_absolute());
    let log = std::fs::read_to_string(tmp.path().join("cargo.log")).unwrap();
    assert!(
        log.contains("install trusty-browser --locked --root"),
        "{log}"
    );
    assert!(
        log.contains("cargo-home cwd="),
        "--root is CARGO_HOME: {log}"
    );
    assert!(log.contains("cwd="), "{log}");
}

/// #13504: `tm fleet init --no-launch` spawns no `cargo install` even with
/// cargo present and says so; a launching `tm fleet init` still installs.
#[test]
fn fleet_init_runs_cargo_install_only_when_it_launches_13504() {
    // `--no-launch`: a toolchain is present and the browser is absent.
    let tmp = tempfile::tempdir().unwrap();
    let mut env = env_in(tmp.path(), Some(fake_cargo(tmp.path())));
    env.cargo_install = CargoInstall::for_fleet_init(false);
    let out = ensure(&env);
    let log = tmp.path().join("cargo.log");
    assert!(
        !log.exists(),
        "--no-launch ran cargo: {}",
        std::fs::read_to_string(&log).unwrap_or_default()
    );
    assert!(!env.cargo_bin.join("trusty-browser-mcp").exists());
    let Install::Missing(why) = &out[0].install else {
        panic!("want Missing, got {:?}", out[0].install);
    };
    assert!(why.contains("--no-launch"), "{why}");
    // The skip names the flag that does build it.
    assert!(why.contains(&format!("tm install {OPT_IN_FLAG}")), "{why}");
    assert_eq!(out[0].register, Register::Skipped);
    // Fail-Open Check: the report line names the skipped install.
    let lines = report_lines(&out);
    assert!(
        lines[0].contains("skipped") && lines[0].contains("--no-launch"),
        "{lines:?}"
    );

    // A launching init: cargo runs and the browser is installed.
    let tmp = tempfile::tempdir().unwrap();
    let mut env = env_in(tmp.path(), Some(fake_cargo(tmp.path())));
    env.cargo_install = CargoInstall::for_fleet_init(true);
    // #14847: `tm fleet init` has no opt-in, so it never registers the browser.
    env.register_opt_in = false;
    let out = ensure(&env);
    assert_eq!(out[0].install, Install::Installed);
    assert_eq!(out[0].register, Register::NotConnected);
    let log = std::fs::read_to_string(tmp.path().join("cargo.log")).unwrap();
    assert!(log.contains("install trusty-browser --locked"), "{log}");
}

/// #13504: `tm install` with a scratch HOME (every path a tempdir, cargo a
/// stub) runs no `cargo install` without [`OPT_IN_FLAG`] and says how to opt
/// in; with the flag it installs.
#[test]
fn tm_install_runs_cargo_install_only_with_the_flag_13504() {
    // No flag: a toolchain is present and the browser is absent.
    let tmp = tempfile::tempdir().unwrap();
    let mut env = env_in(tmp.path(), Some(fake_cargo(tmp.path())));
    env.cargo_install = CargoInstall::for_install(false);
    let out = ensure(&env);
    let log = tmp.path().join("cargo.log");
    assert!(
        !log.exists(),
        "tm install ran cargo without {OPT_IN_FLAG}: {}",
        std::fs::read_to_string(&log).unwrap_or_default()
    );
    assert!(!env.cargo_bin.join("trusty-browser-mcp").exists());
    assert_eq!(out[0].register, Register::Skipped);
    // Fail-Open Check: the line says what was skipped and how to opt in.
    let lines = report_lines(&out);
    assert!(
        lines[0].starts_with("trusty-browser-mcp: skipped: cargo install not run")
            && lines[0].contains(&format!("tm install {OPT_IN_FLAG}")),
        "{lines:?}"
    );

    // With the flag: cargo runs and the browser is installed and registered.
    let tmp = tempfile::tempdir().unwrap();
    let mut env = env_in(tmp.path(), Some(fake_cargo(tmp.path())));
    env.cargo_install = CargoInstall::for_install(true);
    let out = ensure(&env);
    assert_eq!(out[0].install, Install::Installed);
    assert_eq!(out[0].register, Register::Added);
    let log = std::fs::read_to_string(tmp.path().join("cargo.log")).unwrap();
    assert!(log.contains("install trusty-browser --locked"), "{log}");
}

#[test]
fn cargo_install_failure_is_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let env = env_in(tmp.path(), Some(fake_cargo(tmp.path())));
    let out = ensure(&env);
    // #11909: the computer crate is unpublished: skipped without cargo, not
    // registered, browser unaffected. #11795: it is never registered anyway.
    assert!(matches!(&out[1].install, Install::Missing(w) if w == UNPUBLISHED_HOWTO));
    assert_eq!(out[1].register, Register::NotAdded);
    assert_eq!(out[0].register, Register::Added);
    assert!(
        mcp_config::get_server(&env.config_dir, "trusty-computer-mcp")
            .unwrap()
            .is_none()
    );
}

/// #11909: a published server whose `cargo install` exits non-zero is
/// `Missing` with a "failed" reason, and is not registered.
#[test]
fn a_failed_cargo_install_of_a_published_server_is_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("failing-cargo");
    // #12173: write via exec_stub so no write fd is open when cargo is exec'd.
    trusty_common::exec_stub::write_executable(&path, "#!/bin/sh\nexit 101\n").unwrap();
    let env = env_in(tmp.path(), Some(path));
    let out = ensure(&env);
    let Install::Missing(why) = &out[0].install else {
        panic!("want Missing, got {:?}", out[0].install);
    };
    assert!(why.contains("failed"), "{why}");
    assert!(why.contains("cargo install trusty-browser"), "{why}");
    assert_eq!(out[0].register, Register::Skipped);
    assert!(
        mcp_config::get_server(&env.config_dir, "trusty-browser-mcp")
            .unwrap()
            .is_none()
    );
}

#[test]
fn missing_cargo_is_reported_and_registration_skipped() {
    let tmp = tempfile::tempdir().unwrap();
    let env = env_in(tmp.path(), None);
    let out = ensure(&env);
    assert_eq!(
        out[0].install,
        Install::Missing("no `cargo` on PATH".into())
    );
    // #11909: an unpublished server names its own reason; cargo is not consulted.
    assert_eq!(out[1].install, Install::Missing(UNPUBLISHED_HOWTO.into()));
    assert_eq!(out[0].register, Register::Skipped);
    // #11795: trusty-computer is never registered, binary or not.
    assert_eq!(out[1].register, Register::NotAdded);
}

#[test]
fn a_second_run_changes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let env = env_in(tmp.path(), None);
    place_bins(&env);
    let first: Vec<Register> = ensure(&env).into_iter().map(|o| o.register).collect();
    // #11795: the opted-in browser is registered; trusty-computer never is.
    assert_eq!(first, [Register::Added, Register::NotAdded]);
    let file = env.config_dir.join(".claude.json");
    let before = std::fs::read(&file).unwrap();
    let second = ensure(&env);
    assert!(second.iter().all(|o| o.install == Install::Present));
    let second: Vec<Register> = second.into_iter().map(|o| o.register).collect();
    assert_eq!(second, [Register::Unchanged, Register::NotAdded]);
    assert_eq!(std::fs::read(&file).unwrap(), before);
}

#[test]
fn a_user_edited_entry_is_kept_and_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let env = env_in(tmp.path(), None);
    place_bins(&env);
    let mine = serde_json::json!({"type":"stdio","command":"/opt/mine","args":["--x"]});
    mcp_config::add_server(&env.config_dir, "trusty-browser-mcp", mine.clone()).unwrap();
    let out = ensure(&env);
    assert!(matches!(&out[0].register, Register::KeptExisting(h) if h.contains("/opt/mine")));
    let got = mcp_config::get_server(&env.config_dir, "trusty-browser-mcp").unwrap();
    assert_eq!(got, Some(mine));
    assert!(report_lines(&out)[0].contains("NOT changed"));
}

/// #14847: a present browser is registered only on the opt-in, and without it
/// nothing is written; trusty-computer is never registered (#11795).
#[test]
fn the_browser_is_registered_only_on_opt_in_14847() {
    for opt_in in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let mut env = env_in(tmp.path(), None);
        env.register_opt_in = opt_in;
        place_bins(&env);
        let out = ensure(&env);
        let want = if opt_in {
            Register::Added
        } else {
            Register::NotConnected
        };
        assert_eq!(out[0].register, want);
        assert_eq!(out[1].register, Register::NotAdded);
        let got = mcp_config::get_server(&env.config_dir, "trusty-browser-mcp").unwrap();
        assert_eq!(got.is_some(), opt_in);
        // A later run without the opt-in keeps what is there.
        env.register_opt_in = false;
        let again = ensure(&env);
        let kept = if opt_in {
            Register::Unchanged
        } else {
            Register::NotConnected
        };
        assert_eq!(again[0].register, kept);
    }
}

/// #14847 Fail-Open Check: a config that cannot be read or parsed is `Failed`,
/// with or without the opt-in, and is not moved or rewritten.
#[test]
fn an_unreadable_config_is_failed_never_not_connected_14847() {
    for (text, mode) in [("{ not json", 0o644), ("[]", 0o644), ("{}", 0o000)] {
        for opt_in in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let mut env = env_in(tmp.path(), None);
            env.register_opt_in = opt_in;
            std::fs::create_dir_all(&env.config_dir).unwrap();
            let file = env.config_dir.join(".claude.json");
            std::fs::write(&file, text).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
            let got = register(&env, &SERVERS[0]);
            assert!(
                matches!(got, Register::Failed(_)),
                "{text} {mode:o}: {got:?}"
            );
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
        }
    }
}

/// #14847 Fail-Open Check: a malformed config is `Failed` with the browser
/// binary present or absent, with or without the opt-in, and stays
/// byte-identical. Valid configs with no binary stay `Skipped`.
#[test]
fn a_malformed_config_is_failed_with_or_without_the_binary_14847() {
    let run = |text: &str, present: bool, opt_in: bool| {
        let tmp = tempfile::tempdir().unwrap();
        let mut env = env_in(tmp.path(), None);
        env.register_opt_in = opt_in;
        env.cargo_install = CargoInstall::for_install(opt_in);
        if present {
            std::fs::write(env.cargo_bin.join("trusty-browser-mcp"), "#!/bin/sh\n").unwrap();
        }
        std::fs::create_dir_all(&env.config_dir).unwrap();
        let file = env.config_dir.join(".claude.json");
        std::fs::write(&file, text).unwrap();
        let out = ensure(&env);
        assert_eq!(std::fs::read(&file).unwrap(), text.as_bytes(), "{text}");
        let line = report_lines(&out)[0].clone();
        (out[0].register.clone(), line)
    };
    let bad = [
        "{ not json",
        r#"{"mcpServers":"x"}"#,
        r#"{"mcpServers":[]}"#,
        r#"{"mcpServers":1}"#,
        r#"{"mcpServers":null}"#,
    ];
    let mut wrong = Vec::new();
    for text in bad {
        for (present, opt_in) in [(false, false), (false, true), (true, false), (true, true)] {
            // `catch_unwind`: list every wrong case, a changed file included.
            let got = std::panic::catch_unwind(|| run(text, present, opt_in));
            let ok =
                matches!(&got, Ok((Register::Failed(_), l)) if l.contains("registration FAILED"));
            if !ok {
                wrong.push(format!("{text} present={present} opt_in={opt_in}: {got:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    for text in ["{}", r#"{"mcpServers":{}}"#] {
        for opt_in in [false, true] {
            let (register, line) = run(text, false, opt_in);
            assert_eq!(register, Register::Skipped);
            assert!(line.ends_with("not registered (binary missing)"), "{line}");
        }
    }
}

#[test]
fn an_unwritable_config_is_failed_not_added() {
    let tmp = tempfile::tempdir().unwrap();
    let env = env_in(tmp.path(), None);
    place_bins(&env);
    std::fs::create_dir_all(&env.config_dir).unwrap();
    std::fs::set_permissions(&env.config_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let out = ensure(&env);
    std::fs::set_permissions(&env.config_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        matches!(out[0].register, Register::Failed(_)),
        "{:?}",
        out[0].register
    );
    // #11795: trusty-computer is never added, so there is nothing to fail.
    assert_eq!(out[1].register, Register::NotAdded);
    assert!(!env.config_dir.join(".claude.json").exists());
}

/// #11795: tm's old trusty-computer entry in a config it cannot write is
/// `Failed` and stays; the browser entry is never a removal candidate.
#[test]
fn an_unwritable_config_is_failed_not_removed() {
    let tmp = tempfile::tempdir().unwrap();
    let mut env = env_in(tmp.path(), None);
    env.register_opt_in = false;
    place_bins(&env);
    for s in SERVERS {
        mcp_config::add_server(&env.config_dir, s.bin, entry(&env, &s)).unwrap();
    }
    std::fs::set_permissions(&env.config_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let out = ensure(&env);
    std::fs::set_permissions(&env.config_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(out[0].register, Register::Unchanged);
    assert!(
        matches!(out[1].register, Register::Failed(_)),
        "{:?}",
        out[1].register
    );
    for s in SERVERS {
        let kept = mcp_config::get_server(&env.config_dir, s.bin).unwrap();
        assert_eq!(kept, Some(entry(&env, &s)));
    }
}

#[test]
fn report_lines_never_call_a_failure_registered() {
    let out = vec![
        Outcome {
            bin: "trusty-browser-mcp",
            install: Install::Present,
            register: Register::Failed("denied".into()),
        },
        Outcome {
            bin: "trusty-computer-mcp",
            install: Install::Missing("no `cargo` on PATH".into()),
            register: Register::Skipped,
        },
    ];
    let lines = report_lines(&out);
    assert_eq!(lines.len(), 2, "no grant line for an unregistered server");
    assert!(lines[0].contains("registration FAILED: denied"));
    assert!(!lines[0].contains("; registered"));
    assert!(lines[1].contains("not registered"));
    // #11795: a trusty-computer cleanup failure is no "registration FAILED",
    // and its installed binary still gets the grant line.
    let mut out = out;
    out[1].install = Install::Present;
    out[1].register = Register::Failed("denied".into());
    let lines = report_lines(&out);
    assert!(
        lines[1].contains("user-scope cleanup FAILED: denied"),
        "{lines:?}"
    );
    assert!(!lines[1].contains("registration FAILED"), "{lines:?}");
    assert!(lines[2].contains("Accessibility"), "{lines:?}");
}

#[test]
fn registered_servers_print_their_grant() {
    let tmp = tempfile::tempdir().unwrap();
    let env = env_in(tmp.path(), None);
    place_bins(&env);
    let lines = report_lines(&ensure(&env));
    assert!(lines.iter().any(|l| l.contains("Connect")));
    assert!(
        lines
            .iter()
            .any(|l| l.contains("Accessibility and Screen Recording"))
    );
}

#[test]
fn doctor_rows_report_each_fact() {
    let tmp = tempfile::tempdir().unwrap();
    let env = env_in(tmp.path(), None);
    let rows = doctor_rows(&env);
    assert_eq!(rows[0].status, CheckStatus::Warn);
    assert!(rows[0].message.contains("installed=false registered=false"));
    place_bins(&env);
    ensure(&env);
    // #11795: trusty-computer installed with no user-scope entry is healthy.
    let rows = doctor_rows(&env);
    assert!(rows.iter().all(|r| r.status == CheckStatus::Ok), "{rows:?}");
    assert!(rows[0].message.contains("command-path-exists=true"));
    assert!(rows[1].message.contains("registered=false"));
}

/// #11909 AC1: `tm install` never runs `cargo install` for an unpublished
/// crate, and the published one still installs.
#[test]
fn install_never_runs_cargo_for_an_unpublished_server() {
    let tmp = tempfile::tempdir().unwrap();
    let env = env_in(tmp.path(), Some(fake_cargo(tmp.path())));
    let out = ensure(&env);
    let log = std::fs::read_to_string(tmp.path().join("cargo.log")).unwrap();
    // Named, not filtered on `published`, so flipping the flag goes red.
    assert!(!log.contains("trusty-computer"), "cargo ran: {log}");
    assert!(log.contains("install trusty-browser --locked"), "{log}");
    assert_eq!(out[0].install, Install::Installed);
    let lines = report_lines(&out);
    let computer = lines.iter().find(|l| l.starts_with("trusty-computer-mcp"));
    assert!(
        computer.is_some_and(|l| l.contains("not published to crates.io")),
        "{lines:?}"
    );
    assert!(!lines.iter().any(|l| l.contains("failed")), "{lines:?}");
}

/// #11909 AC2: an unpublished server the host never set up is an info line
/// naming how to get it, never a Warn or Fail; once present it is graded.
#[test]
fn doctor_lists_an_absent_unpublished_server_as_optional() {
    let tmp = tempfile::tempdir().unwrap();
    let env = env_in(tmp.path(), None);
    let rows = doctor_rows(&env);
    let computer = &rows[1];
    assert_eq!(computer.status, CheckStatus::Ok, "{computer:?}");
    assert!(computer.message.starts_with("info: trusty-computer-mcp"));
    assert!(
        computer
            .message
            .contains("optional, not published to crates.io")
    );
    assert!(computer.message.contains("source checkout"));
    // #11795: the binary with no user-scope entry is set up.
    let bin = env.cargo_bin.join("trusty-computer-mcp");
    std::fs::write(&bin, "#!/bin/sh\n").unwrap();
    assert_eq!(doctor_rows(&env)[1].status, CheckStatus::Ok);
    // A half set-up unpublished server is still a Warn: an entry, no binary.
    std::fs::remove_file(&bin).unwrap();
    mcp_config::add_server(&env.config_dir, SERVERS[1].bin, entry(&env, &SERVERS[1])).unwrap();
    assert_eq!(doctor_rows(&env)[1].status, CheckStatus::Warn);
}

#[test]
fn a_hung_cargo_install_is_killed_at_the_deadline() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("hung-cargo");
    // `exec` so the sleep is the child itself: killing it leaves no orphan.
    // #12173: write via exec_stub so no write fd is open when cargo is exec'd.
    trusty_common::exec_stub::write_executable(&path, "#!/bin/sh\nexec sleep 20\n").unwrap();
    let mut env = env_in(tmp.path(), Some(path));
    env.install_timeout = Duration::from_secs(1);
    let start = Instant::now();
    let got = ensure_binary(&env, &SERVERS[0]);
    let took = start.elapsed();
    assert_eq!(
        got,
        Install::Missing("cargo install timed out after 1 s".into())
    );
    assert!(took < Duration::from_secs(10), "waited {took:?}");
}

/// Whether `pid` still names a process (a zombie counts as alive).
fn pid_alive(pid: i32) -> bool {
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
}

#[test]
fn a_timeout_kills_the_whole_process_group() {
    let tmp = tempfile::tempdir().unwrap();
    let pidfile = tmp.path().join("grandchild.pid");
    let path = tmp.path().join("forking-cargo");
    // A background grandchild: `Child::kill` on the shell alone would orphan it.
    let script = format!(
        "#!/bin/sh\nsleep 30 &\necho $! > '{}'\nwait\n",
        pidfile.display()
    );
    // #12173: write via exec_stub so no write fd is open when cargo is exec'd.
    trusty_common::exec_stub::write_executable(&path, script).unwrap();
    let mut env = env_in(tmp.path(), Some(path));
    // #12173: under load a 1 s deadline fired before the shell wrote the pid.
    env.install_timeout = Duration::from_secs(5);
    let got = ensure_binary(&env, &SERVERS[0]);
    assert_eq!(
        got,
        Install::Missing("cargo install timed out after 5 s".into())
    );
    let pid: i32 = std::fs::read_to_string(&pidfile)
        .expect("fake cargo wrote the grandchild pid")
        .trim()
        .parse()
        .unwrap();
    // The orphaned/killed grandchild is reaped by init asynchronously.
    let gone_by = Instant::now() + Duration::from_secs(5);
    while pid_alive(pid) && Instant::now() < gone_by {
        std::thread::sleep(Duration::from_millis(50));
    }
    let alive = pid_alive(pid);
    if alive {
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(pid),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
    assert!(!alive, "grandchild {pid} survived the timeout");
}

#[test]
fn doctor_rows_leave_a_malformed_config_untouched() {
    let tmp = tempfile::tempdir().unwrap();
    let env = env_in(tmp.path(), None);
    std::fs::create_dir_all(&env.config_dir).unwrap();
    let file = env.config_dir.join(".claude.json");
    std::fs::write(&file, "{ not json, oauth: secret").unwrap();
    let rows = doctor_rows(&env);
    assert!(
        rows.iter().all(|r| r.status == CheckStatus::Unknown),
        "{rows:?}"
    );
    assert_eq!(std::fs::read(&file).unwrap(), b"{ not json, oauth: secret");
    let names: Vec<_> = std::fs::read_dir(&env.config_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names.len(), 1, "no .corrupt sibling: {names:?}");
}

/// The trusty-computer row of an installed, unregistered server.
const COMPUTER_UNREGISTERED: &str =
    "trusty-computer-mcp: installed=true registered=false command-path-exists=false";

/// #14991: an installed browser without an entry is the default since #14977:
/// an `ok` info row with the command that connects it, in the JSON report too.
/// The same state of trusty-computer is an `ok` row too: tm never registers
/// it at user scope (#11795).
#[test]
fn doctor_shows_an_unconnected_browser_as_information_14991() {
    use trusty_mpm::core::doctor::DoctorReport;
    for config in [None, Some("{}"), Some(r#"{"mcpServers":{}}"#)] {
        let tmp = tempfile::tempdir().unwrap();
        let env = env_in(tmp.path(), None);
        place_bins(&env);
        if let Some(text) = config {
            std::fs::create_dir_all(&env.config_dir).unwrap();
            std::fs::write(env.config_dir.join(".claude.json"), text).unwrap();
        }
        let mut rows = doctor_rows(&env);
        assert_eq!(rows[1].status, CheckStatus::Ok, "{rows:?}");
        assert_eq!(rows[1].message, COMPUTER_UNREGISTERED);
        rows.truncate(1);
        assert_eq!(
            rows[0].message,
            "info: trusty-browser-mcp: installed; browser tools are not connected; \
             to connect them, run `tm install --install-mcp-servers`"
        );
        let json = serde_json::to_value(DoctorReport::from_checks(rows)).unwrap();
        assert_eq!(json["overall"], "ok", "{json}");
        assert_eq!(json["checks"][0]["status"], "ok", "{json}");
    }
}

/// #14991 Fail-Open Check: a config that does not parse, or whose `mcpServers`
/// is no object, is `Unknown` for the browser and names the file to repair,
/// never "not registered" or "not connected". The trusty-computer row keeps its
/// text and level, and the file is not changed.
#[test]
fn doctor_names_a_broken_config_to_repair_14991() {
    for (text, parses) in [
        ("{ not json", false),
        (r#"{"mcpServers":"x"}"#, true),
        (r#"{"mcpServers":[]}"#, true),
        (r#"{"mcpServers":null}"#, true),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let env = env_in(tmp.path(), None);
        place_bins(&env);
        std::fs::create_dir_all(&env.config_dir).unwrap();
        let file = env.config_dir.join(".claude.json");
        std::fs::write(&file, text).unwrap();
        let why = match serde_json::from_str::<Value>(text) {
            Ok(_) => format!("`mcpServers` in {} is not a JSON object", file.display()),
            Err(e) => format!("{} is not valid JSON: {e}", file.display()),
        };
        let rows = doctor_rows(&env);
        assert_eq!(rows[0].status, CheckStatus::Unknown, "{text}: {rows:?}");
        assert_eq!(
            rows[0].message,
            format!("trusty-browser-mcp: config unreadable: {why}; the file must be repaired")
        );
        let (status, message) = if parses {
            // #11795: an installed trusty-computer without an entry is `Ok`.
            (CheckStatus::Ok, COMPUTER_UNREGISTERED.to_owned())
        } else {
            let message = format!("trusty-computer-mcp: config unreadable: {why}");
            (CheckStatus::Unknown, message)
        };
        assert_eq!(rows[1].status, status, "{text}: {rows:?}");
        assert_eq!(rows[1].message, message);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
    }
}

/// #14991: an entry whose command path does not exist still warns, with the
/// server's binary present or absent.
#[test]
fn doctor_warns_on_an_entry_whose_command_is_missing_14991() {
    for installed in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let env = env_in(tmp.path(), None);
        if installed {
            place_bins(&env);
        }
        let gone = tmp.path().join("gone");
        let entry = mcp_config::build_stdio_entry(&gone.to_string_lossy(), &[], &Map::new());
        for s in SERVERS {
            mcp_config::add_server(&env.config_dir, s.bin, entry.clone()).unwrap();
        }
        for (row, s) in doctor_rows(&env).iter().zip(SERVERS) {
            assert_eq!(row.status, CheckStatus::Warn, "{row:?}");
            assert_eq!(
                row.message,
                format!(
                    "{}: installed={installed} registered=true command-path-exists=false",
                    s.bin
                )
            );
        }
    }
}

/// A fake `tctl` that logs its arguments and exits `code`; never the real one.
fn fake_tctl(tmp: &Path, code: i32) -> PathBuf {
    let path = tmp.join(format!("fake-tctl-{code}"));
    let log = tmp.join("tctl.log");
    let script = format!(
        "#!/bin/sh\necho \"$@\" >> '{}'\nexit {code}\n",
        log.display()
    );
    // #12173: same ETXTBSY race as `fake_cargo`; this test execs both.
    trusty_common::exec_stub::write_executable(&path, script).unwrap();
    path
}

/// The outcome list `ensure` gives when this run's `cargo install` placed the
/// browser.
fn browser_installed() -> Vec<Outcome> {
    vec![Outcome {
        bin: "trusty-browser-mcp",
        install: Install::Installed,
        register: Register::Added,
    }]
}

/// Why (#11587): `tm install` signs the browser binaries through `tctl sign`,
/// and each binary's line follows tctl's exit code; only exit 0 is "signed",
/// and exit 2 (tctl too old) and exit 3 (no identity) do not fail the run.
/// What: with both binaries present, a fake tctl exiting 0, 3, 2 and 1 gives
/// one line per binary each time; asserts the call is `sign trusty-browser
/// --dir <cargo_bin>`, the wording and the `failed` flag per exit code.
/// Test: This is the test.
#[test]
fn browser_signing_reports_each_binary_by_tctl_exit_code() {
    for (code, want, failed) in [
        (0, "signed with Developer ID", false),
        (3, "NOT signed: no Developer ID Application identity", false),
        (
            2,
            "NOT signed: this tctl has no `trusty-browser` sign target",
            false,
        ),
        (1, "NOT signed: `tctl sign trusty-browser` failed", true),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mut env = env_in(tmp.path(), None);
        for b in BROWSER_BINS {
            std::fs::write(env.cargo_bin.join(b), "#!/bin/sh\n").unwrap();
        }
        env.tctl = Some(fake_tctl(tmp.path(), code));
        let signing = sign_browser(&env, &browser_installed());
        let lines = &signing.lines;
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].starts_with("trusty-browser: "), "{lines:?}");
        assert!(lines[1].starts_with("trusty-browser-mcp: "), "{lines:?}");
        assert!(lines.iter().all(|l| l.contains(want)), "{code}: {lines:?}");
        assert_eq!(signing.failed, failed, "exit {code}");
        let log = std::fs::read_to_string(tmp.path().join("tctl.log")).unwrap();
        assert_eq!(
            log.trim(),
            format!("sign trusty-browser --dir {}", env.cargo_bin.display())
        );
    }
}

/// Why (#11587): Fail-Open Check. No tctl is a NOT-signed warning line, not
/// silence and not success, and not a failed run (a clean-config `tm install`
/// exits 0); a browser that did not install signs nothing.
/// What: no tctl gives a `NOT signed` line naming tctl and not `failed`; a
/// `Missing` browser install, or no binary on disk, gives nothing and no tctl
/// call.
/// Test: This is the test.
#[test]
fn browser_signing_never_claims_signed_without_tctl_or_a_binary() {
    let tmp = tempfile::tempdir().unwrap();
    let mut env = env_in(tmp.path(), None);
    std::fs::write(env.cargo_bin.join("trusty-browser-mcp"), "#!/bin/sh\n").unwrap();
    let signing = sign_browser(&env, &browser_installed());
    assert_eq!(signing.lines.len(), 1, "{signing:?}");
    assert!(
        signing.lines[0].contains("NOT signed: no `tctl` found"),
        "{signing:?}"
    );
    assert!(!signing.failed, "{signing:?}");

    env.tctl = Some(fake_tctl(tmp.path(), 0));
    let missing = vec![Outcome {
        bin: "trusty-browser-mcp",
        install: Install::Missing("no `cargo` on PATH".into()),
        register: Register::Skipped,
    }];
    assert_eq!(sign_browser(&env, &missing), BrowserSigning::default());
    std::fs::remove_file(env.cargo_bin.join("trusty-browser-mcp")).unwrap();
    assert_eq!(
        sign_browser(&env, &browser_installed()),
        BrowserSigning::default()
    );
    assert!(!tmp.path().join("tctl.log").exists(), "tctl must not run");
}

/// Why (#11587, code-critic on PR #12137): `tm install` re-signed the browser
/// on every run, looking the identity up each time, though the binary had not
/// changed.
/// What: both browser binaries already in place (`ensure` reports `Present`);
/// a full `run_with` with signing on succeeds, prints nothing for signing and
/// never runs tctl.
/// Test: This is the test.
#[test]
fn a_present_browser_is_not_signed_again() {
    let tmp = tempfile::tempdir().unwrap();
    let mut env = env_in(tmp.path(), None);
    place_bins(&env);
    std::fs::write(env.cargo_bin.join("trusty-browser"), "#!/bin/sh\n").unwrap();
    env.tctl = Some(fake_tctl(tmp.path(), 1));
    let out = ensure(&env);
    assert_eq!(out[0].install, Install::Present);
    assert_eq!(sign_browser(&env, &out), BrowserSigning::default());
    assert!(run_with(&env, true).is_ok());
    assert!(!tmp.path().join("tctl.log").exists(), "tctl must not run");
}

/// Why (#11587, code-critic on PR #12137): `tm install` exited 0 when the
/// browser it had just installed failed to sign.
/// What: a fake cargo installs the browser and a fake tctl exits 1 (identity
/// configured, sign failed): `run_with` is `Err`. The same run with no tctl,
/// tctl exiting 2 (too old) or 3 (no identity), or signing off (not macOS)
/// is `Ok`.
/// Test: This is the test.
#[test]
fn a_failed_browser_sign_fails_the_run() {
    let cases = [
        (Some(1), true, true),
        (None, true, false),
        (Some(2), true, false),
        (Some(3), true, false),
        (Some(1), false, false),
    ];
    for (code, sign, fails) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let mut env = env_in(tmp.path(), Some(fake_cargo(tmp.path())));
        env.tctl = code.map(|c| fake_tctl(tmp.path(), c));
        let run = run_with(&env, sign);
        assert_eq!(run.is_err(), fails, "exit {code:?}, sign {sign}: {run:?}");
        if let Err(e) = run {
            assert!(e.to_string().contains("not signed"), "{e}");
        }
    }
}

/// #12443: tctl's Architect setup reads the trusty-browser part of `tm install`
/// and `tm fleet init` from this output, so the text is pinned here.
/// What: the browser row prefix, its failed-build and failed-registration
/// words, and the sign error `run_with` returns.
/// Test: This is the test.
#[test]
fn tctl_matches_the_browser_failure_text() {
    // #12443: tctl matches this text (`fleet_init_step.rs`, `BROWSER_ROW*`).
    let rows = report_lines(&[Outcome {
        bin: "trusty-browser-mcp",
        install: Install::Missing("no `cargo` on PATH".into()),
        register: Register::Skipped,
    }]);
    assert!(
        rows[0].starts_with("trusty-browser-mcp: skipped: "),
        "{rows:?}"
    );
    let rows = report_lines(&[Outcome {
        bin: "trusty-browser-mcp",
        install: Install::Present,
        register: Register::Failed("denied".into()),
    }]);
    assert!(rows[0].starts_with("trusty-browser-mcp: "), "{rows:?}");
    assert!(rows[0].contains("registration FAILED"), "{rows:?}");
    // #14847: an unconnected browser reads as neither skipped nor failed.
    let rows = report_lines(&[Outcome {
        bin: "trusty-browser-mcp",
        install: Install::Present,
        register: Register::NotConnected,
    }]);
    assert_eq!(
        rows,
        [
            "trusty-browser-mcp: installed; browser tools are not connected; to connect them, \
          run `tm install --install-mcp-servers`"
        ]
    );
    let rows = report_lines(&browser_installed());
    assert!(rows[0].starts_with("trusty-browser-mcp: "), "{rows:?}");
    assert!(!rows[0].contains("skipped: "), "{rows:?}");
    // #12443: tctl matches this text (`BROWSER_NOT_SIGNED`).
    let tmp = tempfile::tempdir().unwrap();
    let mut env = env_in(tmp.path(), Some(fake_cargo(tmp.path())));
    env.tctl = Some(fake_tctl(tmp.path(), 1));
    let err = run_with(&env, true).expect_err("a failed sign fails the run");
    assert!(
        err.to_string()
            .contains("trusty-browser was installed but not signed"),
        "{err}"
    );
}

/// A real failed browser sign: fake cargo installs it, fake tctl exits 1.
fn failed_sign_result(tmp: &Path) -> anyhow::Result<()> {
    let mut env = env_in(tmp, Some(fake_cargo(tmp)));
    env.tctl = Some(fake_tctl(tmp, 1));
    run_with(&env, true)
}

/// Why (#12447): `tctl install` (#12443) reads the sign text as "only the
/// browser is unsigned"; a hooks failure must never be hidden behind it.
/// What: hooks wiring fails and the browser sign fails; the verdict is the
/// hooks error and lacks `installed but not signed`.
/// Test: This is the test.
#[test]
fn a_hooks_failure_is_reported_before_a_browser_sign_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let signing = failed_sign_result(tmp.path());
    assert!(signing.is_err(), "the sign must fail for this test to bite");
    let hooks = Err(anyhow::anyhow!("refusing to bake the ephemeral build path"));
    let err = crate::commands::install::finish_install(hooks, signing)
        .expect_err("a hooks failure must fail the install");
    let text = format!("{err:#}");
    assert!(text.contains("refusing to bake"), "{text}");
    assert!(text.contains("hooks were not wired"), "{text}");
    assert!(!text.contains("installed but not signed"), "{text}");
}

/// Why (#12447): the same guarantee for `tm fleet init`.
/// What: a FAILED init step and a failed browser sign: the verdict is the
/// init failure and lacks `installed but not signed`.
/// Test: This is the test.
#[test]
fn a_failed_init_step_is_reported_before_a_browser_sign_failure() {
    use crate::commands::fleet::{InitReport, Step, init_verdict};
    let tmp = tempfile::tempdir().unwrap();
    let signing = failed_sign_result(tmp.path());
    assert!(signing.is_err(), "the sign must fail for this test to bite");
    let report = InitReport {
        steps: vec![Step::Failed("seed the Architect directory".to_owned())],
        ..InitReport::default()
    };
    let err = init_verdict(&report, signing).expect_err("a failed step must fail init");
    let text = format!("{err:#}");
    assert!(text.contains("tm fleet init failed"), "{text}");
    assert!(!text.contains("installed but not signed"), "{text}");
    // #13045: the cause reaches stderr, not only the stdout report.
    assert!(text.contains("seed the Architect directory"), "{text}");
}

/// Why (#13045): an installer shows only the last stderr line, so the init
/// and relaunch errors must name the cause, not only point at stdout.
/// What: two FAILED steps; each verdict names the first and not the second;
/// a report with no FAILED step is `Ok`.
/// Test: This is the test.
#[test]
fn the_verdict_names_the_first_failed_step_13045() {
    use crate::commands::fleet::{InitReport, Step, failed_verdict, init_verdict};
    let first = "could not create the Intent Ledger in local/il (boom)";
    let steps = vec![
        Step::Changed("seeded".to_owned()),
        Step::Failed(first.to_owned()),
        Step::Failed("the second failure".to_owned()),
    ];
    let report = InitReport {
        steps: steps.clone(),
        ..InitReport::default()
    };
    let init = format!(
        "{:#}",
        init_verdict(&report, Ok(())).expect_err("must fail")
    );
    assert!(
        init.starts_with(&format!("tm fleet init failed: {first}")),
        "{init}"
    );
    assert!(!init.contains("the second failure"), "{init}");
    let relaunch = format!(
        "{:#}",
        failed_verdict("relaunch", &steps).expect_err("must fail")
    );
    assert!(
        relaunch.starts_with(&format!("tm fleet relaunch failed: {first}")),
        "{relaunch}"
    );
    let skipped = [Step::Skipped("python3 not found".to_owned())];
    assert!(failed_verdict("init", &skipped).is_ok());
}

/// Why (#11795): a tm session runs at most 3 MCP servers by default, so
/// `tm install` and `tm fleet init` must never add trusty-computer at user
/// scope.
/// What: for every `CargoInstall` choice the two commands make, with the
/// binaries already in place or left to cargo, and with or without the opt-in,
/// `ensure` leaves no `trusty-computer-mcp` entry in the user-scope config and
/// its line names the per-project opt-in.
/// Test: This is the test.
#[test]
fn install_and_fleet_init_write_no_user_scope_computer_entry_11795() {
    let choices = [
        CargoInstall::for_install(false),
        CargoInstall::for_install(true),
        CargoInstall::for_fleet_init(false),
        CargoInstall::for_fleet_init(true),
    ];
    for choice in choices {
        for (placed, opt_in) in [(true, false), (true, true), (false, false), (false, true)] {
            let tmp = tempfile::tempdir().unwrap();
            let mut env = env_in(tmp.path(), Some(fake_cargo(tmp.path())));
            env.cargo_install = choice;
            env.register_opt_in = opt_in;
            if placed {
                place_bins(&env);
            }
            let out = ensure(&env);
            let case = format!("{choice:?} placed={placed} opt_in={opt_in}");
            let got = mcp_config::get_server(&env.config_dir, "trusty-computer-mcp").unwrap();
            assert_eq!(got, None, "{case}");
            let lines = report_lines(&out);
            let computer = lines
                .iter()
                .find(|l| l.starts_with("trusty-computer-mcp: "));
            assert!(
                computer.is_some_and(|l| l.contains("tm mcp add --project trusty-computer-mcp")),
                "{case}: {lines:?}"
            );
        }
    }
}

/// Why (#11795): configs written before the fix still hold tm's computer
/// entry at user scope; no other entry is touched, tm's browser entry included.
/// What: without the opt-in, the user-scope config holds tm's exact computer
/// and browser entries and an unrelated server. `ensure` removes only the
/// first, says so, and a second run writes nothing.
/// Test: This is the test.
#[test]
fn a_tm_written_user_scope_entry_is_removed_and_others_kept_11795() {
    let tmp = tempfile::tempdir().unwrap();
    let mut env = env_in(tmp.path(), None);
    env.register_opt_in = false;
    place_bins(&env);
    for s in SERVERS {
        mcp_config::add_server(&env.config_dir, s.bin, entry(&env, &s)).unwrap();
    }
    let other = serde_json::json!({"type":"stdio","command":"/opt/gworkspace-mcp"});
    mcp_config::add_server(&env.config_dir, "gworkspace", other.clone()).unwrap();

    let lines = report_lines(&ensure(&env));
    let get = |name| mcp_config::get_server(&env.config_dir, name).unwrap();
    assert_eq!(get("trusty-computer-mcp"), None, "{lines:?}");
    assert_eq!(get("trusty-browser-mcp"), Some(entry(&env, &SERVERS[0])));
    assert_eq!(get("gworkspace"), Some(other));
    assert!(lines[0].contains("already registered"), "{lines:?}");
    let computer = lines
        .iter()
        .find(|l| l.starts_with("trusty-computer-mcp: "));
    assert!(
        computer.is_some_and(|l| l.contains("removed the user-scope entry tm wrote")),
        "{lines:?}"
    );
    let file = env.config_dir.join(".claude.json");
    let before = std::fs::read(&file).unwrap();
    ensure(&env);
    assert_eq!(std::fs::read(&file).unwrap(), before, "a second run wrote");
}

/// Why (#11795): tm never registers trusty-computer at user scope, so the
/// exact entry an older tm wrote goes on every run, opt-in or not.
/// What: tm's exact computer entry is `Removed`, the line names the
/// per-project opt-in, and the operator's edited entry survives a later run.
/// Test: This is the test.
#[test]
fn a_tm_written_computer_entry_is_removed_on_every_run_11795() {
    for opt_in in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let mut env = env_in(tmp.path(), None);
        env.register_opt_in = opt_in;
        place_bins(&env);
        let computer = &SERVERS[1];
        mcp_config::add_server(&env.config_dir, computer.bin, entry(&env, computer)).unwrap();
        let out = ensure(&env);
        assert_eq!(out[1].register, Register::Removed, "opt_in={opt_in}");
        let got = mcp_config::get_server(&env.config_dir, computer.bin).unwrap();
        assert_eq!(got, None, "opt_in={opt_in}");
        let lines = report_lines(&out);
        let line = lines
            .iter()
            .find(|l| l.starts_with("trusty-computer-mcp: "));
        assert!(
            line.is_some_and(|l| l.contains("removed the user-scope entry tm wrote")),
            "{lines:?}"
        );
        assert!(
            line.is_some_and(|l| l.contains("tm mcp add --project")),
            "{lines:?}"
        );
        // Any other entry is the operator's and is kept.
        let mine = serde_json::json!({"type":"stdio","command":"/opt/mine","args":["--x"]});
        mcp_config::add_server(&env.config_dir, computer.bin, mine.clone()).unwrap();
        let again = ensure(&env);
        assert!(matches!(&again[1].register, Register::KeptExisting(h) if h.contains("/opt/mine")));
        let got = mcp_config::get_server(&env.config_dir, computer.bin).unwrap();
        assert_eq!(got, Some(mine));
    }
}

/// Why (#11795): a project that needs the browser or computer server opts in
/// per project, with `tm mcp add --project <bin> <path>`.
/// What: after `ensure` without the opt-in, the declaration that opt-in makes
/// (`declare_project_server` with tm's entry) puts both servers in the
/// project's `.mcp.json` with their approval, and the user scope stays empty.
/// Test: This is the test.
#[test]
fn a_project_opt_in_still_declares_browser_and_computer_11795() {
    let tmp = tempfile::tempdir().unwrap();
    let mut env = env_in(tmp.path(), None);
    env.register_opt_in = false;
    place_bins(&env);
    ensure(&env);
    let project = tmp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    for s in SERVERS {
        let done = trusty_mpm::core::project_mcp_local_approval::declare_project_server(
            &project,
            s.bin,
            entry(&env, &s),
        )
        .unwrap();
        assert!(done.entry_changed && done.approval.added, "{}", s.bin);
    }
    let text = std::fs::read_to_string(project.join(mcp_config::MCP_JSON)).unwrap();
    let json: Value = serde_json::from_str(&text).unwrap();
    for s in SERVERS {
        let want = env.cargo_bin.join(s.bin);
        assert_eq!(
            json["mcpServers"][s.bin]["command"],
            want.to_string_lossy().as_ref(),
            "{text}"
        );
        let user = mcp_config::get_server(&env.config_dir, s.bin).unwrap();
        assert_eq!(user, None, "{} at user scope", s.bin);
    }
}

/// Why (#11795, code-critic on 239f8b4882): the user-scope cleanup read the
/// config through `get_server`, which renames a malformed `.claude.json` to a
/// quarantine copy and reports nothing wrong, on every host.
/// What: a malformed managed config stays byte-identical with no sibling,
/// and each server's outcome is `Failed`: the browser's printed as a failed
/// registration (#14847, which tctl reads), trusty-computer's as a cleanup
/// failure.
/// Test: This is the test.
#[test]
fn a_malformed_config_is_left_untouched_and_failed_11795() {
    let tmp = tempfile::tempdir().unwrap();
    let env = env_in(tmp.path(), None);
    std::fs::create_dir_all(&env.config_dir).unwrap();
    let file = env.config_dir.join(".claude.json");
    std::fs::write(&file, "{ not json, oauth: secret").unwrap();
    let out = ensure(&env);
    assert_eq!(std::fs::read(&file).unwrap(), b"{ not json, oauth: secret");
    let names: Vec<_> = std::fs::read_dir(&env.config_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names.len(), 1, "no quarantine sibling: {names:?}");
    for o in &out {
        assert!(matches!(o.register, Register::Failed(_)), "{o:?}");
    }
    let lines = report_lines(&out);
    assert!(lines[0].contains("registration FAILED"), "{lines:?}");
    assert!(lines[1].contains("user-scope cleanup FAILED"), "{lines:?}");
}

/// The sorted file names in `dir`.
fn dir_names(dir: &Path) -> Vec<std::ffi::OsString> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    names.sort();
    names
}

/// A write another process makes between the check and the removal: the
/// config no longer parses.
fn write_malformed_config(config_dir: &Path) {
    std::fs::write(config_dir.join(".claude.json"), "{ not json, oauth: secret").unwrap();
}

/// A write another process makes between the check and the removal: the
/// computer entry is gone.
fn write_config_without_the_entry(config_dir: &Path) {
    std::fs::write(config_dir.join(".claude.json"), r#"{"mcpServers":{}}"#).unwrap();
}

/// A write another process makes between the check and the removal: the
/// operator replaced the computer entry with their own.
fn write_config_with_an_operator_entry(config_dir: &Path) {
    let mine = r#"{"mcpServers":{"trusty-computer-mcp":{"type":"stdio","command":"/opt/mine"}}}"#;
    std::fs::write(config_dir.join(".claude.json"), mine).unwrap();
}

/// Why (#11795, code-critic on 0914cb9f7a12): the check and the removal read
/// the config twice, and the removal's read quarantined a config that stopped
/// parsing in between, then reported `Removed`.
/// What: tm's computer entry is in place at the check; `BEFORE_REMOVE` writes
/// a malformed config before the removal. The outcome is `Failed`, printed as
/// a cleanup failure, and the file stays byte-identical with no sibling.
/// Test: This is the test.
#[test]
fn a_malformed_write_before_removal_is_failed_not_quarantined_11795() {
    let tmp = tempfile::tempdir().unwrap();
    let mut env = env_in(tmp.path(), None);
    env.register_opt_in = false;
    place_bins(&env);
    let computer = &SERVERS[1];
    mcp_config::add_server(&env.config_dir, computer.bin, entry(&env, computer)).unwrap();
    let before = dir_names(&env.config_dir);
    super::config::BEFORE_REMOVE.set(Some(write_malformed_config));
    let out = ensure(&env);
    assert!(
        super::config::BEFORE_REMOVE.take().is_none(),
        "the seam never ran"
    );
    assert!(
        matches!(out[1].register, Register::Failed(_)),
        "{:?}",
        out[1].register
    );
    let lines = report_lines(&out);
    assert!(lines[1].contains("user-scope cleanup FAILED"), "{lines:?}");
    let file = env.config_dir.join(".claude.json");
    assert_eq!(std::fs::read(&file).unwrap(), b"{ not json, oauth: secret");
    assert_eq!(dir_names(&env.config_dir), before, "no quarantine sibling");
}

/// Why (#11795, code-critic on 0914cb9f7a12): an entry that went or changed
/// between the check and the removal was reported `Removed`, and a changed
/// entry, the operator's, was deleted.
/// What: per case, `BEFORE_REMOVE` rewrites the config before the removal.
/// The outcome is `NotAdded`, and whatever the other writer left stays.
/// Test: This is the test.
#[test]
fn an_entry_gone_or_changed_before_removal_is_not_added_11795() {
    // Case name, the `BEFORE_REMOVE` hook, and the entry the hook leaves.
    type Case = (&'static str, fn(&Path), Option<Value>);
    let cases: [Case; 2] = [
        ("gone", write_config_without_the_entry, None),
        (
            "changed",
            write_config_with_an_operator_entry,
            Some(serde_json::json!({"type":"stdio","command":"/opt/mine"})),
        ),
    ];
    for (case, hook, left) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let mut env = env_in(tmp.path(), None);
        env.register_opt_in = false;
        place_bins(&env);
        let computer = &SERVERS[1];
        mcp_config::add_server(&env.config_dir, computer.bin, entry(&env, computer)).unwrap();
        super::config::BEFORE_REMOVE.set(Some(hook));
        let out = ensure(&env);
        assert!(
            super::config::BEFORE_REMOVE.take().is_none(),
            "{case}: the seam never ran"
        );
        assert_eq!(out[1].register, Register::NotAdded, "{case}");
        let got = mcp_config::get_server(&env.config_dir, computer.bin).unwrap();
        assert_eq!(got, left, "{case}");
    }
}
