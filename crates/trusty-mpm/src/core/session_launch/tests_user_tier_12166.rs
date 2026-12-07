//! #12166: `prepare_session` and `prepare_session_with_style_and_native` put
//! the user tier where `CLAUDE_CONFIG_DIR` points, and keep `<home>/.claude`
//! when it is unset.
//!
//! What: each test points `$HOME` at a temp home and `CLAUDE_CONFIG_DIR` at a
//! separate temp dir (or clears it), prepares a session through the real
//! pipeline, and asserts where the trust seed lands. Both variables are
//! process-global, so every test is `#[serial]` and restores them on drop.

use std::path::Path;

use tempfile::{TempDir, tempdir};

use super::tests::EnvVarGuard;
use super::{prepare_session, prepare_session_with_style_and_native};
use crate::core::paths::FrameworkPaths;

/// A managed-project layout under `base`, so the roster deploy lands in the
/// workspace and never under the home being asserted on.
fn managed_fw(base: &Path, workspace: &Path) -> FrameworkPaths {
    let mut fw = FrameworkPaths::for_managed_project(base, workspace);
    fw.trusty_mpm_root = None;
    fw
}

/// The fixture dirs: a home, a config dir, a framework base and a workspace.
struct Dirs {
    home: TempDir,
    config_dir: TempDir,
    base: TempDir,
    workspace: TempDir,
}

fn dirs() -> Dirs {
    Dirs {
        home: tempdir().expect("home"),
        config_dir: tempdir().expect("config dir"),
        base: tempdir().expect("base"),
        workspace: tempdir().expect("workspace"),
    }
}

/// Asserts the trust seed is in `<config_dir>/.claude.json` and nothing is
/// under `<home>/.claude` or `<home>/.claude.json`.
fn assert_user_tier_in_config_dir(d: &Dirs) {
    let seed = std::fs::read_to_string(d.config_dir.path().join(".claude.json"))
        .expect("#12166: the trust seed must land in <CLAUDE_CONFIG_DIR>/.claude.json");
    assert!(
        seed.contains(&d.workspace.path().to_string_lossy().to_string()),
        "the config dir's seed must name the prepared workspace: {seed}"
    );
    for stray in [".claude", ".claude.json"] {
        assert!(
            !d.home.path().join(stray).exists(),
            "#12166: nothing may be written to <home>/{stray} when CLAUDE_CONFIG_DIR is set"
        );
    }
}

#[test]
#[serial_test::serial]
fn prepare_session_writes_the_user_tier_under_claude_config_dir_12166() {
    let d = dirs();
    let _home = EnvVarGuard::set("HOME", d.home.path());
    let _ccd = EnvVarGuard::set("CLAUDE_CONFIG_DIR", d.config_dir.path());
    let fw = managed_fw(d.base.path(), d.workspace.path());

    prepare_session(&fw, d.workspace.path()).expect("prep succeeds");

    assert_user_tier_in_config_dir(&d);
}

#[test]
#[serial_test::serial]
fn prepare_session_with_style_and_native_writes_the_user_tier_under_claude_config_dir_12166() {
    let d = dirs();
    let _home = EnvVarGuard::set("HOME", d.home.path());
    let _ccd = EnvVarGuard::set("CLAUDE_CONFIG_DIR", d.config_dir.path());
    let fw = managed_fw(d.base.path(), d.workspace.path());

    prepare_session_with_style_and_native(&fw, d.workspace.path(), None, true)
        .expect("prep succeeds");

    assert_user_tier_in_config_dir(&d);
}

/// With `CLAUDE_CONFIG_DIR` unset, the trust seed stays at `<home>/.claude.json`.
#[test]
#[serial_test::serial]
fn prepare_session_keeps_the_home_user_tier_when_claude_config_dir_is_unset_12166() {
    let d = dirs();
    let _home = EnvVarGuard::set("HOME", d.home.path());
    let _ccd = EnvVarGuard::clear("CLAUDE_CONFIG_DIR");
    let fw = managed_fw(d.base.path(), d.workspace.path());

    prepare_session(&fw, d.workspace.path()).expect("prep succeeds");

    let seed = std::fs::read_to_string(d.home.path().join(".claude.json"))
        .expect("the unset default seeds <home>/.claude.json");
    assert!(
        seed.contains(&d.workspace.path().to_string_lossy().to_string()),
        "the home seed must name the prepared workspace: {seed}"
    );
    assert!(
        !d.config_dir.path().join(".claude.json").exists(),
        "an unset CLAUDE_CONFIG_DIR must not reach the unnamed config dir"
    );
}
