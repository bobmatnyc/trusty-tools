// Build-script provenance policy, `include!`d by `build.rs` and by
// `tests/build_provenance.rs` (#13064).
//
// Why: `GET /health` reports the commit that built the console, so the
// running build can be proven without a restart log. A build script cannot be
// unit tested in place, so the policy lives in this file and is spliced into
// both the build script and a test target.
// What: `provenance_lines` returns the `cargo:` lines (rerun rules and the
// `GIT_COMMIT_HASH`, `GIT_COMMIT_HASH_FULL`, `GIT_DIRTY` values). The logic is
// copied from `crates/trusty-assistants/build_git_paths.rs` and
// `build_provenance.rs` and keeps their #8787 and #11733 rules; change both
// copies together. It sits outside the canonical UI block that
// `scripts/check_buildrs_sync.sh` compares. No `use` item and no inner doc
// comment: `include!` splices it into two different crate roots.
// Test: `crates/trusty-console/tests/build_provenance.rs`.

/// The `cargo:` lines (rerun rules and `GIT_*` values) for the package at
/// `manifest_dir`.
///
/// Why (#11733): a cargo-managed source (a `cargo install --git` checkout or
/// a registry package) never changes in place, so a path rule on it lets
/// cargo reuse an earlier rev's stamp. A developer checkout still needs its
/// own `HEAD` and `index` watched, or a commit would not refresh the stamp.
/// What: the git values come from the repository found above `manifest_dir`
/// only when that repository tracks this package's `Cargo.toml`; otherwise
/// they are `"unknown"` and `GIT_DIRTY` is `"0"`. A cargo-managed source gets
/// no `rerun-if-changed` line from here. Any other tree watches this file and
/// `Cargo.toml`, plus its own repository's `HEAD` and `index` when it has one.
/// Test: `package_with_no_git_of_its_own_reports_unknown`,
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
        for file in ["build_provenance.rs", "Cargo.toml"] {
            lines.push(format!("cargo:rerun-if-changed={file}"));
        }
    }

    let unknown = || "unknown".to_string();
    let short = query(&["rev-parse", "--short", "HEAD"]).unwrap_or_else(unknown);
    let full = query(&["rev-parse", "HEAD"]).unwrap_or_else(unknown);
    let dirty = match query(&["status", "--porcelain"]) {
        Some(out) if porcelain_is_dirty(&out) => "1",
        _ => "0",
    };
    lines.push(format!("cargo:rustc-env=GIT_COMMIT_HASH={short}"));
    lines.push(format!("cargo:rustc-env=GIT_COMMIT_HASH_FULL={full}"));
    lines.push(format!("cargo:rustc-env=GIT_DIRTY={dirty}"));
    lines
}

/// The real `HEAD` and `index` paths of the checkout holding `start_dir`.
///
/// Why (#8787): `.git` sits above `crates/<name>/`, and inside a `git
/// worktree` it is a FILE pointing at the worktree's own git dir, which owns
/// the `HEAD` and `index` that describe this checkout.
/// What: walks `start_dir` and its ancestors for a `.git` entry. A directory
/// is used directly; a file is parsed for its `gitdir:` line, resolved
/// against the file's parent. `None` when no `.git` exists up to the root.
fn resolve_git_watch_paths(
    start_dir: &std::path::Path,
) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let mut dir = start_dir.to_path_buf();
    loop {
        let candidate = dir.join(".git");
        if candidate.is_dir() {
            return Some((candidate.join("HEAD"), candidate.join("index")));
        }
        if candidate.is_file() {
            let contents = std::fs::read_to_string(&candidate).ok()?;
            let gitdir_line = contents
                .lines()
                .find_map(|line| line.trim().strip_prefix("gitdir:"))?;
            let worktree_git_dir = dir.join(gitdir_line.trim());
            let worktree_git_dir = worktree_git_dir.canonicalize().unwrap_or(worktree_git_dir);
            return Some((
                worktree_git_dir.join("HEAD"),
                worktree_git_dir.join("index"),
            ));
        }
        if !dir.pop() {
            return None;
        }
    }
}

/// Whether `git status --porcelain` output means the tree differs from the
/// commit it reports.
///
/// What (#11733): `true` when any non-blank line names a change other than
/// cargo's own untracked `?? .cargo-ok` marker. Lines are compared trimmed,
/// because `git_in` trims the whole output.
fn porcelain_is_dirty(porcelain: &str) -> bool {
    porcelain
        .lines()
        .map(str::trim)
        .any(|line| !line.is_empty() && line != "?? .cargo-ok")
}

/// Whether cargo unpacked this package itself rather than a developer
/// checking it out.
///
/// What: walks up from `manifest_dir`; `true` at the first directory holding
/// cargo's `.cargo-ok` marker, `false` at the first holding `.git` without
/// one, so a marker above an unrelated repository root is never reached.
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
/// repository is the one found from `dir`, never one a git hook exported.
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
