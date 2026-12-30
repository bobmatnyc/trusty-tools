//! `tm fleet init` in a bare repository (#14431).
//!
//! Why: `tm fleet init` runs `git init` in every directory without a `.git`,
//! a bare repository included. The new repository hides the bare one, and with
//! it the owner, from the check the Architect's launch makes afterwards.
//! What: the built `tm fleet init --no-launch` in a [`FleetEnv`], on a damaged
//! bare repository with and without an owner config, and on a readable one.
//! Test: this file IS the test; run with
//! `cargo test -p trusty-mpm --test integration fleet_init_damaged_bare_14431::`.

use std::path::Path;
use std::process::Output;

use trusty_common::install_paths::MPM_DIR_NAME;

use crate::common::damaged_bare::{GIT_ERROR, bare, bare_without, damaged_bare, tree};
use crate::tm_fleet::{FleetEnv, dir_arg, text};

/// `tm fleet init --no-launch` in `dir`, with `<home>/repos` as repos root.
fn init(env: &FleetEnv, dir: &Path) -> Output {
    env.tm_with_env(
        &["fleet", "init", "--no-launch", "--dir", dir_arg(dir)],
        "TRUSTY_MPM_REPOS_ROOT",
        &env.home.path().join("repos"),
    )
}

/// Put one owner file under the repos root of [`init`].
fn owner_config(env: &FleetEnv) {
    let owner = env.home.path().join("repos").join("acme");
    std::fs::create_dir_all(&owner).expect("owner dir");
    std::fs::write(
        owner.join(".trusty-mpm-owner.toml"),
        "[mcp]\ndeny = [\"heygen\"]\n",
    )
    .expect("owner file");
}

/// With an owner config on the host, `init` fails with the git error before
/// its first write.
#[test]
fn fleet_init_refuses_a_damaged_bare_repository_when_an_owner_config_exists_14431() {
    let env = FleetEnv::new();
    owner_config(&env);
    let dir = damaged_bare(&env.dir());
    let before = tree(&dir);
    let out = init(&env, &dir);
    assert!(!dir.join(".git").exists(), "ran git init: {}", text(&out));
    assert_eq!(tree(&dir), before, "wrote in the folder: {}", text(&out));
    assert!(!out.status.success(), "{}", text(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains(GIT_ERROR), "{}", text(&out));
    let grant = env.home.path().join(MPM_DIR_NAME).join("config.toml");
    assert!(!grant.exists(), "the grant was written: {}", text(&out));
}

/// Without an owner config `init` goes on, names the damage and creates no
/// repository.
#[test]
fn fleet_init_goes_on_in_a_damaged_bare_repository_without_an_owner_config_14431() {
    let env = FleetEnv::new();
    let dir = damaged_bare(&env.dir());
    let out = init(&env, &dir);
    assert!(!dir.join(".git").exists(), "ran git init: {}", text(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains(GIT_ERROR), "{}", text(&out));
    assert!(dir.join(".trusty-mpm.toml").exists(), "{}", text(&out));
}

/// A readable bare repository is a repository: it gets no second one either.
#[test]
fn fleet_init_leaves_a_bare_repository_as_it_is_14431() {
    let env = FleetEnv::new();
    let dir = bare(&env.dir());
    let out = init(&env, &dir);
    assert!(!dir.join(".git").exists(), "ran git init: {}", text(&out));
    assert!(dir.join(".trusty-mpm.toml").exists(), "{}", text(&out));
}

/// A bare repository that lost its `HEAD` is refused like a damaged one.
#[test]
fn fleet_init_refuses_a_bare_repository_without_a_head_14431() {
    let env = FleetEnv::new();
    owner_config(&env);
    let dir = bare_without(&env.dir(), &["HEAD"]);
    let before = tree(&dir);
    let out = init(&env, &dir);
    assert_eq!(tree(&dir), before, "wrote in the folder: {}", text(&out));
    assert!(!out.status.success(), "{}", text(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains(GIT_ERROR), "{}", text(&out));
}
