//! #13351: a spawned `tm` in a sandbox, with the caller's own env around it.
//!
//! Why: `TRUSTY_MPM_CONFIG_DIR` counts only for the process's own home, so an
//! in-process test would have to change env that parallel tests share.
//! What: each test spawns the built `tm` with the sandbox env set on the child
//! only, then reads what the child wrote.
//! Test: the two tests below.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use trusty_mpm::core::architect_compat::ARCHITECT_PROFILE_ID;
use trusty_mpm::core::session_profile::SESSION_PROFILE_ENV;
use trusty_mpm::runtime::launch_spec::LaunchSpec;

use super::common;

/// Every file under `dir`, with its bytes.
fn tree_bytes(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        for entry in std::fs::read_dir(&cur).expect("read_dir") {
            let path = entry.expect("entry").path();
            if std::fs::symlink_metadata(&path).expect("lstat").is_dir() {
                stack.push(path);
            } else {
                out.insert(path.clone(), std::fs::read(&path).expect("read"));
            }
        }
    }
    out
}

/// `tm` with `HOME=<home>` in the sandbox `<sandbox>`.
fn tm_in(sandbox: &Path, home: &Path) -> std::process::Command {
    let mut cmd = common::tm_command_in(home);
    cmd.env("TRUSTY_SANDBOX", "1")
        .env("TRUSTY_DATA_DIR_OVERRIDE", sandbox.join("data"));
    cmd
}

/// #13351: `tm validate --repair` run with `HOME=<sandbox>/home` and an
/// inherited `TRUSTY_MPM_CONFIG_DIR` naming the live config dir refuses, names
/// that dir, and leaves it byte-identical.
///
/// Red before the fix: the env var won over the sandbox home, so `tm` wrote
/// into the live dir.
/// Test: itself.
#[test]
fn a_sandboxed_repair_refuses_an_inherited_config_dir_outside_13351() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let base = std::fs::canonicalize(tmp.path()).expect("canonical");
    let (sandbox, live, work) = (base.join("sbx"), base.join("live"), base.join("work"));
    let home = sandbox.join("home");
    for dir in [&home, &live, &work] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }
    std::fs::write(live.join("operator.txt"), "operator\n").expect("seed");
    let before = tree_bytes(&live);

    let out = tm_in(&sandbox, &home)
        .env("TRUSTY_MPM_CONFIG_DIR", &live)
        .args(["validate", "--repair", "--path"])
        .arg(&work)
        .output()
        .expect("run tm");

    assert_eq!(tree_bytes(&live), before, "the live config dir changed");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains(&live.display().to_string()), "{err}");
}

/// #13351: the launch shim in a sandboxed pane that keeps the caller's own
/// `HOME` redeems the Architect grant the client issued under `<sandbox>/home`.
///
/// What: the grant is issued as `send_client_spec` issues it; the shim runs
/// outside tmux, so it passes the grant and then refuses for want of a tmux
/// session. Nothing is spawned. Red before the fix: the shim looked under the
/// caller's home only and refused the grant as never issued.
/// Test: itself.
#[test]
fn a_sandboxed_pane_with_the_real_home_redeems_its_architect_grant_13351() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let base = std::fs::canonicalize(tmp.path()).expect("canonical");
    let (sandbox, real_home) = (base.join("sbx"), base.join("real-home"));
    let sandbox_home = sandbox.join("home");
    for dir in [&sandbox_home, &real_home] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }
    let marker = base.join("ran");
    let spec = LaunchSpec {
        session_id: String::new(),
        launch_id: "aaaabbbbccccddddeeeeffff00013351".to_owned(),
        cwd: base.clone(),
        program: "/bin/sh".to_owned(),
        args: vec!["-c".to_owned(), format!("touch '{}'", marker.display())],
        env_unset: Vec::new(),
        env_set: vec![(
            SESSION_PROFILE_ENV.to_owned(),
            ARCHITECT_PROFILE_ID.to_owned(),
        )],
    };
    let dir = trusty_mpm::runtime::cli_launch::spec_dir(Some(&sandbox_home)).expect("spec dir");
    let path = spec.write_in(&dir).expect("write spec");
    let root = trusty_mpm::core::config_base::framework_root_under(&sandbox_home);
    let grant = trusty_mpm::runtime::architect_grant::issue(&root, &spec).expect("issue");

    let out = tm_in(&sandbox, &real_home)
        .arg(trusty_mpm::core::spawn_disclaim::PANE_DISCLAIM_SUBCOMMAND)
        .arg("--launch-spec")
        .arg(&path)
        .output()
        .expect("run the shim");

    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("its tmux session cannot be read"), "{err}");
    assert!(!grant.exists(), "the grant is used up");
    assert!(!marker.exists(), "nothing was started");
}
