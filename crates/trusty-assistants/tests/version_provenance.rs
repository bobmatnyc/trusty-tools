//! Integration test (#4260): `ta --version` names the commit that built
//! the binary, and says the same thing every time it is asked.
//!
//! Why: the version string used to end in `build #N`, a counter read from
//! `.trusty-agents/state/build.json` and incremented by the `--version` path
//! itself — so the SAME installed binary reported `build #2435` then
//! `build #2440` across successive runs. A number that changes per invocation
//! cannot identify a build, and it read exactly like one, so a stale binary
//! sat unnoticed and was reported as a code bug. This drives the REAL built
//! binary rather than calling `build_info::version_string()` in-process,
//! because the defect lived in the CLI path (which counter it printed and the
//! disk write it performed), not in the formatter.
//! What: runs `--version` three times from an isolated `$HOME`/cwd and asserts
//! the three stdouts are byte-identical, that the string carries the crate
//! version and the compile-time short SHA, and that no `build #` counter
//! survives anywhere in it. #11733: the build script's provenance rules,
//! spliced in from `build_provenance.rs`, run against git fixtures: a package
//! with no `.git` of its own, a clean `cargo install --git` checkout, and a
//! developer checkout.
//! Test: this file IS the test.

use std::path::Path;

use tempfile::TempDir;

mod common;

// #11733: the same source `build.rs` splices in; `build_provenance.rs` calls
// into `build_git_paths.rs`, so both are included.
include!("../build_git_paths.rs");
include!("../build_provenance.rs");

/// Short git SHA baked in by `build.rs` for THIS compilation of the crate.
///
/// Why: `cargo:rustc-env` reaches every target in the package, so the test
/// binary and the `ta` binary are stamped with the same value — the
/// assertion compares the binary's claim against the build's own record
/// instead of re-shelling out to git.
const GIT_HASH: &str = env!("GIT_COMMIT_HASH");

/// Run `ta --version` in `dir` with an isolated `$HOME` and no ambient
/// project hint (#4826), returning stdout.
fn version_stdout(dir: &TempDir) -> String {
    // #11632: `common::ta` sets the isolated `$HOME` and clears the hints.
    let out = common::ta(dir)
        .arg("--version")
        .output()
        .expect("spawn `ta --version`");
    assert!(
        out.status.success(),
        "`--version` should exit 0; stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Why: this is the #4260 defect itself — the same binary must not describe
/// itself differently on the second and third ask.
/// Test: itself.
#[test]
fn version_output_is_identical_across_invocations() {
    let tmp = tempfile::TempDir::new().unwrap();
    let first = version_stdout(&tmp);
    let second = version_stdout(&tmp);
    let third = version_stdout(&tmp);

    assert_eq!(
        first, second,
        "`--version` must be stable across invocations of the same binary"
    );
    assert_eq!(
        second, third,
        "`--version` must be stable across invocations of the same binary"
    );
}

/// Why: stability alone is satisfied by printing nothing useful. The string
/// must also identify WHICH source produced the binary — the question the
/// 2026-07-28 stale-build incident could not answer without a `strings` dump.
/// Test: itself.
#[test]
fn version_output_names_the_commit_that_built_it() {
    let tmp = tempfile::TempDir::new().unwrap();
    let out = version_stdout(&tmp);

    assert!(
        out.contains(env!("CARGO_PKG_VERSION")),
        "`--version` must carry the crate version: {out}"
    );
    assert!(
        out.contains(GIT_HASH),
        "`--version` must carry the build's short SHA ({GIT_HASH}): {out}"
    );
}

/// Why: the counter is the misleading half of #4260 — a `build #N` token in
/// `--version` is a build identity claim the number cannot honour.
/// Test: itself.
#[test]
fn version_output_carries_no_per_invocation_counter() {
    let tmp = tempfile::TempDir::new().unwrap();
    let out = version_stdout(&tmp);

    assert!(
        !out.contains("build #"),
        "`--version` must not present a per-invocation counter: {out}"
    );
}

/// Why: `--version` is run by scripts and CI; it has no business creating a
/// state directory or mutating a counter file to answer a read-only question.
/// Test: itself.
#[test]
fn version_output_writes_nothing_to_the_working_directory() {
    let tmp = tempfile::TempDir::new().unwrap();
    let _ = version_stdout(&tmp);

    let entries: Vec<_> = std::fs::read_dir(tmp.path())
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name())
        .collect();
    assert!(
        entries.is_empty(),
        "`--version` must not write to the working directory, found: {entries:?}"
    );
}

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
        ])
        .args([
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

/// A repository at `root` with `crates/pkg/Cargo.toml` committed; returns
/// the package directory.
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

/// Why (#11733): a crates.io package, or any package with no `.git` of its
/// own, sitting inside an unrelated repository took that repository's SHA
/// and dirty flag, and its rerun rules let cargo keep the stamp across
/// builds. It must say the rev is unknown and leave reruns to cargo.
/// Test: itself.
#[test]
fn build_with_no_git_of_its_own_reports_unknown_not_an_enclosing_repo() {
    let tmp = TempDir::new().expect("tempdir");
    let outer = tmp.path().join("outer");
    committed_package(&outer);
    let outer_sha = fixture_git(&outer, &["rev-parse", "--short", "HEAD"]);
    // A registry-style package: cargo's marker, no `.git`, untracked by `outer`.
    let pkg = outer.join("vendor").join("pkg-0.1.0");
    std::fs::create_dir_all(&pkg).expect("mkdir package");
    std::fs::write(pkg.join("Cargo.toml"), "[package]\nname = \"pkg\"\n").expect("write");
    std::fs::write(pkg.join(".cargo-ok"), "{\"v\":1}").expect("write marker");

    let lines = provenance_lines(&pkg);

    assert!(
        has_line(&lines, "cargo:rustc-env=GIT_COMMIT_HASH=unknown"),
        "{lines:?}"
    );
    assert!(
        has_line(&lines, "cargo:rustc-env=GIT_COMMIT_HASH_FULL=unknown"),
        "{lines:?}"
    );
    assert!(
        has_line(&lines, "cargo:rustc-env=GIT_COMMIT_DATE=unknown"),
        "{lines:?}"
    );
    assert!(has_line(&lines, "cargo:rustc-env=GIT_DIRTY=0"), "{lines:?}");
    assert!(
        !lines.iter().any(|l| l.contains(&outer_sha)),
        "the enclosing repository's SHA {outer_sha} leaked in: {lines:?}"
    );
    assert!(
        !lines
            .iter()
            .any(|l| l.starts_with("cargo:rerun-if-changed=")),
        "a cargo-managed source must leave reruns to cargo: {lines:?}"
    );
}

/// Why (#11733): a `cargo install --git` of a clean commit was stamped
/// `-dirty` by cargo's own `.cargo-ok`, and its rerun rule watched that
/// checkout's `.git/HEAD`, so the next rev's install reused the stamp.
/// Test: itself.
#[test]
fn clean_cargo_git_checkout_reports_its_commit_without_dirty() {
    let tmp = TempDir::new().expect("tempdir");
    let pkg = committed_package(tmp.path());
    std::fs::write(tmp.path().join(".cargo-ok"), "").expect("write marker");
    let short = fixture_git(tmp.path(), &["rev-parse", "--short", "HEAD"]);
    let full = fixture_git(tmp.path(), &["rev-parse", "HEAD"]);

    let lines = provenance_lines(&pkg);

    assert!(
        has_line(&lines, &format!("cargo:rustc-env=GIT_COMMIT_HASH={short}")),
        "{lines:?}"
    );
    assert!(
        has_line(
            &lines,
            &format!("cargo:rustc-env=GIT_COMMIT_HASH_FULL={full}")
        ),
        "{lines:?}"
    );
    assert!(has_line(&lines, "cargo:rustc-env=GIT_DIRTY=0"), "{lines:?}");
    assert!(
        !lines
            .iter()
            .any(|l| l.starts_with("cargo:rerun-if-changed=")),
        "a cargo-managed checkout must leave reruns to cargo's rev fingerprint: {lines:?}"
    );
}

/// Why (#8787, kept by #11733): a developer checkout must still rerun the
/// script on a commit or `git add`, and still mark a modified tree dirty.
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
        "cargo:rerun-if-changed=build_git_paths.rs".to_string(),
        "cargo:rerun-if-changed=build_provenance.rs".to_string(),
        "cargo:rerun-if-changed=Cargo.toml".to_string(),
        "cargo:rustc-env=GIT_DIRTY=1".to_string(),
    ] {
        assert!(has_line(&lines, &want), "missing `{want}`: {lines:?}");
    }
}
