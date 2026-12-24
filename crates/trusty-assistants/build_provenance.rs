// Build-script provenance policy, `include!`d by `build.rs` and by
// `tests/version_provenance.rs` (#11733).
//
// Why: the stamp `build.rs` bakes into `ta --version` went stale two ways.
// A `cargo install --git` into a shared CARGO_TARGET_DIR reused an earlier
// rev's build-script output, because that output watched the earlier
// checkout's own `.git/HEAD`, a path no later install touches. And the git
// lookup ran in whatever repository `git` found above the package, so a
// package with no `.git` of its own inside another repository took that
// repository's SHA. A build script cannot be unit tested in place, so this
// file is spliced into a test target the same way `build_git_paths.rs` is.
// What: `provenance_lines` returns every `cargo:` line the script prints
// except `TA_BIN_NAME`. Requires `build_git_paths.rs` to be included first.
// Same splice rules as that file: no `use` item, no inner doc comment.
// Test: `crates/trusty-assistants/tests/version_provenance.rs`.

/// The `cargo:` lines (rerun rules and `GIT_*` values) for the package at
/// `manifest_dir`.
///
/// Why (#11733): cargo fingerprints a build-script run by its
/// `rerun-if-changed` paths when it prints any, and by the package source
/// (the locked git rev, or the registry version) when it prints none. A
/// cargo-managed source never changes in place, so the only correct rerun
/// trigger for it is the source itself; any path rule makes cargo reuse the
/// old output for a new rev. A developer checkout still needs the #8787
/// `HEAD`/`index` rules, or a commit would not refresh the stamp.
/// What: the git values come from the repository found above `manifest_dir`
/// only when that repository tracks this package's `Cargo.toml`; otherwise
/// they are `"unknown"` and `GIT_DIRTY` is `"0"`. A cargo-managed source
/// (see `is_cargo_managed_source`) gets no `rerun-if-changed` line. Any other
/// tree gets the `build_git_paths.rs`, `build_provenance.rs` and `Cargo.toml`
/// rules, plus its own repository's `HEAD` and `index` when it has one.
/// Test: `build_with_no_git_of_its_own_reports_unknown_not_an_enclosing_repo`,
/// `clean_cargo_git_checkout_reports_its_commit_without_dirty`,
/// `local_checkout_watches_its_own_head_and_index`.
fn provenance_lines(manifest_dir: &std::path::Path) -> Vec<String> {
    let watch = resolve_git_watch_paths(manifest_dir);
    let own_repo = watch.is_some()
        && git_in(manifest_dir, &["ls-files", "--error-unmatch", "Cargo.toml"]).is_some();
    let query = |args: &[&str]| own_repo.then(|| git_in(manifest_dir, args)).flatten();

    let mut lines = Vec::new();
    if !is_cargo_managed_source(manifest_dir) {
        if own_repo && let Some((head, index)) = &watch {
            lines.push(format!("cargo:rerun-if-changed={}", head.display()));
            lines.push(format!("cargo:rerun-if-changed={}", index.display()));
        }
        // A `rerun-if-changed` line switches cargo off its whole-package
        // default, so every file the script reads must be named.
        for file in ["build_git_paths.rs", "build_provenance.rs", "Cargo.toml"] {
            lines.push(format!("cargo:rerun-if-changed={file}"));
        }
    }

    let unknown = || "unknown".to_string();
    let short = query(&["rev-parse", "--short", "HEAD"]).unwrap_or_else(unknown);
    let full = query(&["rev-parse", "HEAD"]).unwrap_or_else(unknown);
    let date = query(&["log", "-1", "--format=%cI"]).unwrap_or_else(unknown);
    // #4260: `--porcelain` prints one line per changed or untracked path.
    let dirty = match query(&["status", "--porcelain"]) {
        Some(out) if porcelain_is_dirty(&out) => "1",
        _ => "0",
    };
    lines.push(format!("cargo:rustc-env=GIT_COMMIT_HASH={short}"));
    lines.push(format!("cargo:rustc-env=GIT_COMMIT_HASH_FULL={full}"));
    lines.push(format!("cargo:rustc-env=GIT_COMMIT_DATE={date}"));
    lines.push(format!("cargo:rustc-env=GIT_DIRTY={dirty}"));
    lines
}

/// Whether cargo unpacked this package itself (a `--git` checkout or a
/// registry package) rather than a developer checking it out.
///
/// What: cargo writes a `.cargo-ok` marker at the root of every git checkout
/// and registry package it unpacks. Walks up from `manifest_dir` and answers
/// `true` at the first directory holding `.cargo-ok`, `false` at the first
/// holding `.git` without one, so a marker above an unrelated repository root
/// is never reached.
fn is_cargo_managed_source(manifest_dir: &std::path::Path) -> bool {
    for dir in manifest_dir.ancestors() {
        if dir.join(".cargo-ok").is_file() {
            return true;
        }
        if dir.join(".git").exists() {
            return false;
        }
    }
    false
}

/// Run `git -C dir args`, returning trimmed stdout, or `None` when git is
/// missing, fails, or prints nothing.
///
/// What: `GIT_DIR`, `GIT_WORK_TREE` and `GIT_INDEX_FILE` are removed, so the
/// repository is the one found from `dir` and never one a git hook running
/// the build exported.
fn git_in(dir: &std::path::Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?.trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}
