//! Build script: mint ONE build id per package build, shared by every target
//! this package compiles (#7873), and record the build commit (#13522).
//!
//! Why: #7822 fingerprinted the running executable as `"<mtime>:<size>"` so
//! `tm doctor`'s `daemon_version` check could tell two same-version builds
//! apart. That fingerprint is per-FILE, and this package shipped two `[[bin]]`
//! targets from one source: `tm` runs the check, `trusty-mpm` runs the daemon.
//! One `cargo install` writes them seconds apart, so their fingerprints differ
//! by construction — the observed pair was daemon `1789397245:73209856` against
//! installed `1789397221:73195712` on a fully current install — and the Warn
//! could never clear. A build id has to be a property of the BUILD, not of the
//! file a given process happens to have been launched from, and a build script
//! is the only place in a Cargo package that runs exactly once per build.
//!
//! What: emits `TRUSTY_MPM_BUILD_ID` as nanoseconds since the Unix epoch at the
//! moment this script runs, via `cargo::rustc-env`. Cargo runs the script once
//! and hands the same value to every target it then compiles, so `tm` and
//! `trusty-mpm` carry identical ids; `core::build_identity::build_id` reads it
//! back with `env!`. The `cargo::rerun-if-changed` list below is what makes the
//! id change on a real rebuild and hold still otherwise: Cargo replays a cached
//! script's output when none of the named paths moved, so an unchanged tree
//! keeps its id instead of minting a new one on every `cargo build` — which is
//! also why this cannot loop, the script writes nothing back into the tree.
//!
//! The list names this package's own compiled-in inputs (`src`, the `assets`
//! and `docs` trees reached by `include_str!`, `help.yaml`, the manifest, this
//! file) plus the workspace lockfile, which catches a dependency version
//! change. A source edit in a sibling PATH crate is the one rebuild this does
//! not observe: it relinks both bins without re-running this script, so the id
//! carries over. Watching `crates/` wholesale would fix that at the cost of
//! stat-ing every crate's tree — including the Svelte UI `node_modules` — on
//! every build, which is the worse trade for a diagnostic field.
//!
//! Build commit (#13522): emits `TRUSTY_MPM_GIT_COMMIT`, the 12-digit short SHA
//! `tm --version` prints, only when one is known. A packaged crate (crates.io)
//! reads `git.sha1` from the `.cargo_vcs_info.json` `cargo package` writes, and
//! never runs git, so a tarball unpacked inside some other repo cannot borrow
//! that repo's commit. Otherwise `git rev-parse` runs in the manifest dir: a
//! local checkout, a worktree, and a `cargo install --git` checkout (cargo
//! clones a real `.git` into `~/.cargo/git/checkouts/<repo>/<rev>/`) all answer
//! it. Neither source: no variable, and the version prints bare.
//!
//! A SHA replayed from a cached script run goes stale silently, which is why
//! this script once refused to carry one. So git builds also watch the
//! per-worktree `HEAD`, the checked-out branch ref and `logs/HEAD` (the
//! `crates/trusty-code/build.rs` set): the script reruns when HEAD moves and at
//! no other new time. That costs one rebuild of this package per commit or
//! checkout, the least that keeps the SHA correct.
//!
//! Test: `core::build_identity::tests::build_id_does_not_vary_with_the_executable_file`
//! fails if this script stops being the id's source;
//! `build_id_is_a_nonempty_decimal_counter` pins the shape;
//! `version_names_the_compiled_in_commit` pins the commit's shape. A build
//! script has no `cargo test` target of its own.

use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

/// Digits of the short SHA, matching the form the issue reports (#13522).
const SHORT_SHA: usize = 12;

/// Trimmed stdout of `git <args>`, or `None` on a missing git, a failure, or
/// empty output.
fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    (out.status.success() && !text.is_empty()).then_some(text)
}

/// `git.sha1` from a packaged crate's `.cargo_vcs_info.json`, shortened.
/// `Err(())` when the file is absent, so the caller may fall back to git.
fn packaged_commit() -> Result<Option<String>, ()> {
    let info = std::fs::read_to_string(".cargo_vcs_info.json").map_err(|_| ())?;
    let sha = info
        .split_once("\"sha1\"")
        .and_then(|(_, rest)| rest.split('"').nth(1))
        .filter(|sha| sha.len() >= SHORT_SHA && sha.chars().all(|c| c.is_ascii_hexdigit()));
    Ok(sha.map(|sha| sha[..SHORT_SHA].to_owned()))
}

/// The checkout's HEAD commit, after declaring the git paths that move with it.
fn checkout_commit() -> Option<String> {
    let mut watched = vec![
        git(&["rev-parse", "--git-path", "HEAD"]),
        git(&["rev-parse", "--git-path", "logs/HEAD"]),
    ];
    if let Some(branch) = git(&["symbolic-ref", "--quiet", "HEAD"]) {
        watched.push(git(&["rev-parse", "--git-path", &branch]));
    }
    // Only existing paths: a missing one would rerun this script on every build.
    for path in watched.into_iter().flatten() {
        if let Ok(path) = Path::new(&path).canonicalize() {
            println!("cargo::rerun-if-changed={}", path.display());
        }
    }
    git(&["rev-parse", &format!("--short={SHORT_SHA}"), "HEAD"])
}

fn main() {
    // Declared only when the path EXISTS: Cargo treats a missing
    // `rerun-if-changed` path as perpetually changed, so naming one would
    // re-run this script — and mint a new id — on every single build. The
    // workspace lockfile is the path that can be absent, in a crates.io source
    // tarball, which has no workspace above it.
    for path in [
        "src",
        "assets",
        "docs",
        "help.yaml",
        "Cargo.toml",
        "build.rs",
        "../../Cargo.lock",
    ] {
        if std::path::Path::new(path).exists() {
            println!("cargo::rerun-if-changed={path}");
        }
    }

    // A clock before the Unix epoch is not a reason to fail a build; `0` is a
    // valid id that simply never changes, and the check degrades to the
    // version comparison it had before #7822.
    let build_id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since_epoch| since_epoch.as_nanos());
    println!("cargo::rustc-env=TRUSTY_MPM_BUILD_ID={build_id}");

    // #13522: no commit known means no variable; the build never fails on it.
    let commit = packaged_commit().unwrap_or_else(|()| checkout_commit());
    if let Some(commit) = commit {
        println!("cargo::rustc-env=TRUSTY_MPM_GIT_COMMIT={commit}");
    }
}
