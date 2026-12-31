//! Integration test (#13064): the console build script's git provenance rules.
//!
//! Why: `GET /health` reports the commit `build.rs` stamps, and a build script
//! cannot be unit tested in place. The policy is spliced in here from
//! `build_provenance.rs`, the same source `build.rs` includes.
//! What: runs `provenance_lines` against git fixtures: a package with no
//! `.git` of its own inside another repository, a clean `cargo install --git`
//! checkout, and a developer checkout with a change. The UI rerun directives
//! from `build_ui_rerun.rs` are checked against the same fixtures, so the
//! whole script prints no rerun directive for a cargo-managed source.
//! Test: this file IS the test.

// #14582: own HOME and PATH, set before any test runs.
#[path = "support/isolation.rs"]
mod isolation;

use std::path::Path;

use tempfile::TempDir;

include!("../build_provenance.rs");
include!("../build_ui_rerun.rs");

/// Run a fixture `git` command in `dir` and return its trimmed stdout.
///
/// What: pins an identity, turns signing and hooks off, and drops any
/// `GIT_DIR`-style variable, so the command acts on the fixture repository.
fn fixture_git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A repository at `root` with `crates/pkg/Cargo.toml` committed; returns the
/// package directory.
fn committed_package(root: &Path) -> std::path::PathBuf {
    let pkg = root.join("crates").join("pkg");
    std::fs::create_dir_all(&pkg).expect("mkdir package");
    std::fs::write(pkg.join("Cargo.toml"), "[package]\nname = \"pkg\"\n").expect("write");
    fixture_git(root, &["init", "-q", "."]);
    fixture_git(root, &["add", "crates/pkg/Cargo.toml"]);
    fixture_git(root, &["commit", "-q", "-m", "fixture"]);
    pkg
}

fn has_line(lines: &[String], want: &str) -> bool {
    lines.iter().any(|l| l == want)
}

fn has_rerun(lines: &[String]) -> bool {
    lines
        .iter()
        .any(|l| l.starts_with("cargo:rerun-if-changed="))
}

/// Why (#11733 rule, #13064 copy): a registry-style package with no `.git` of
/// its own, sitting inside an unrelated repository, must not take that
/// repository's SHA or dirty flag, and must leave reruns to cargo.
/// Test: itself.
#[test]
fn package_with_no_git_of_its_own_reports_unknown() {
    let tmp = TempDir::new().expect("tempdir");
    let outer = tmp.path().join("outer");
    committed_package(&outer);
    let outer_sha = fixture_git(&outer, &["rev-parse", "--short", "HEAD"]);
    let pkg = outer.join("vendor").join("trusty-console-0.1.0");
    std::fs::create_dir_all(&pkg).expect("mkdir package");
    std::fs::write(pkg.join("Cargo.toml"), "[package]\nname = \"pkg\"\n").expect("write");
    // The untracked `vendor/` makes `outer` dirty; that must not leak either.
    std::fs::write(pkg.join(".cargo-ok"), "{\"v\":1}").expect("write marker");

    let lines = provenance_lines(&pkg);

    for want in [
        "cargo:rustc-env=GIT_COMMIT_HASH=unknown",
        "cargo:rustc-env=GIT_COMMIT_HASH_FULL=unknown",
        "cargo:rustc-env=GIT_DIRTY=0",
    ] {
        assert!(has_line(&lines, want), "missing `{want}`: {lines:?}");
    }
    assert!(
        !lines.iter().any(|l| l.contains(&outer_sha)),
        "the enclosing repository's SHA {outer_sha} leaked in: {lines:?}"
    );
    assert!(
        !has_rerun(&lines),
        "a cargo-managed source must leave reruns to cargo: {lines:?}"
    );
}

/// Why (#11733 rule): a clean `cargo install --git` checkout must report its
/// commit, not `-dirty` from cargo's own `.cargo-ok`, and print no rerun rule.
/// Test: itself.
#[test]
fn clean_cargo_git_checkout_reports_its_commit_without_dirty() {
    let tmp = TempDir::new().expect("tempdir");
    let pkg = committed_package(tmp.path());
    std::fs::write(tmp.path().join(".cargo-ok"), "").expect("write marker");
    let short = fixture_git(tmp.path(), &["rev-parse", "--short", "HEAD"]);
    let full = fixture_git(tmp.path(), &["rev-parse", "HEAD"]);

    let lines = provenance_lines(&pkg);

    for want in [
        format!("cargo:rustc-env=GIT_COMMIT_HASH={short}"),
        format!("cargo:rustc-env=GIT_COMMIT_HASH_FULL={full}"),
        "cargo:rustc-env=GIT_DIRTY=0".to_string(),
    ] {
        assert!(has_line(&lines, &want), "missing `{want}`: {lines:?}");
    }
    assert!(!has_rerun(&lines), "{lines:?}");
}

/// Why (#8787 rule): a developer checkout reruns the script on a commit or
/// `git add`, and marks a modified tree dirty.
/// Test: itself.
#[test]
fn local_checkout_watches_its_own_head_and_index() {
    let tmp = TempDir::new().expect("tempdir");
    let pkg = committed_package(tmp.path());
    std::fs::write(pkg.join("Cargo.toml"), "[package]\nname = \"changed\"\n").expect("write");
    let git_dir = tmp.path().join(".git");

    let lines = provenance_lines(&pkg);

    for want in [
        format!("cargo:rerun-if-changed={}", git_dir.join("HEAD").display()),
        format!("cargo:rerun-if-changed={}", git_dir.join("index").display()),
        "cargo:rerun-if-changed=build_provenance.rs".to_string(),
        "cargo:rerun-if-changed=Cargo.toml".to_string(),
        "cargo:rustc-env=GIT_DIRTY=1".to_string(),
    ] {
        assert!(has_line(&lines, &want), "missing `{want}`: {lines:?}");
    }
}

/// Why (#13064): cargo falls back to the locked rev only when the build
/// script prints no rerun directive at all. The console's UI directives used
/// to print on every build, so a `cargo install --git` of a later rev reused
/// the earlier rev's stamp.
/// What: for a clean `cargo install --git` checkout and for a registry-style
/// package, the UI directives and the provenance lines together hold no
/// `rerun-if-changed` or `rerun-if-env-changed` line.
/// Test: itself.
#[test]
fn ui_rerun_lines_are_empty_for_a_cargo_managed_source() {
    let tmp = TempDir::new().expect("tempdir");
    let git_pkg = committed_package(&tmp.path().join("git-checkout"));
    std::fs::write(tmp.path().join("git-checkout").join(".cargo-ok"), "").expect("write marker");
    let registry_pkg = tmp.path().join("registry").join("trusty-console-0.1.0");
    std::fs::create_dir_all(&registry_pkg).expect("mkdir package");
    std::fs::write(registry_pkg.join(".cargo-ok"), "{\"v\":1}").expect("write marker");

    for pkg in [git_pkg, registry_pkg] {
        let ui = ui_rerun_lines(&pkg);
        assert!(ui.is_empty(), "{}: {ui:?}", pkg.display());
        let script: Vec<String> = provenance_lines(&pkg).into_iter().chain(ui).collect();
        assert!(
            !script.iter().any(|l| l.starts_with("cargo:rerun-if")),
            "{}: the script must print no rerun directive: {script:?}",
            pkg.display()
        );
    }
}

/// Why (#13064): a developer checkout must keep rerunning the UI build when
/// a UI source or a UI-build switch changes.
/// What: in a checkout with no `.cargo-ok`, `ui_rerun_lines` returns every
/// line of `UI_RERUN_LINES`, both env switches included.
/// Test: itself.
#[test]
fn ui_rerun_lines_watch_the_ui_sources_in_a_developer_checkout() {
    let tmp = TempDir::new().expect("tempdir");
    let pkg = committed_package(tmp.path());

    let ui = ui_rerun_lines(&pkg);

    assert_eq!(ui, UI_RERUN_LINES, "{ui:?}");
    for want in [
        "cargo:rerun-if-env-changed=SKIP_UI_BUILD",
        "cargo:rerun-if-env-changed=FORCE_UI_BUILD",
        "cargo:rerun-if-changed=ui/src",
        "cargo:rerun-if-changed=ui-assistants/src",
    ] {
        assert!(has_line(&ui, want), "missing `{want}`: {ui:?}");
    }
}
