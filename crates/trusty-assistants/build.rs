//! Build script exposing git commit metadata to the binary.
//!
//! Why: Users of the binary benefit from knowing which exact commit produced
//! the running artifact; pairing `CARGO_PKG_VERSION` with the short git SHA
//! gives a deterministic identifier for bug reports and log correlation.
//! What: Queries git at build time and exposes the results to the compiled
//! crate via `cargo:rustc-env` — `GIT_COMMIT_HASH` (short SHA),
//! `GIT_COMMIT_HASH_FULL`, `GIT_COMMIT_DATE` (strict ISO 8601 committer
//! date), and `GIT_DIRTY` (`"1"` when the working tree had uncommitted or
//! untracked changes at build time). Falls back to `"unknown"` when git isn't
//! available or the package has no repository of its own. #11632: the
//! embedded Svelte UI and its `pnpm build` step are gone with the HTTP API.
//! #11733: the values and the rerun rules come from `build_provenance.rs`.
//! Test: `crates/trusty-assistants/tests/version_provenance.rs` asserts the
//! binary's `--version` carries `GIT_COMMIT_HASH`, and covers the provenance
//! rules for a package with no `.git` of its own and a clean git checkout.

// #8787: the pure git-dir resolution, shared verbatim with the test target
// that covers it. See `build_git_paths.rs` for why it is `include!`d.
include!("build_git_paths.rs");
// #11733: the provenance values and rerun rules, shared with
// `tests/version_provenance.rs`.
include!("build_provenance.rs");

fn main() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("."));
    // #11733: a cargo-managed source gets no rerun rule, so a new git rev
    // reruns this script instead of reusing an earlier rev's stamp.
    for line in provenance_lines(&manifest_dir) {
        println!("{line}");
    }
    emit_bin_name();
}

/// Export the main binary's name, read from this crate's `Cargo.toml`.
///
/// Why: #11632 renamed the binary `tagent` to `ta`. The name used to be
/// written in the manifest, the help text, the clap command names and the
/// tests separately, so a rename had to find every copy. The manifest's
/// `[[bin]]` entry is now the one place it is written.
/// What: finds the `[[bin]]` table whose `path` is `src/main.rs` and emits its
/// `name` as `cargo:rustc-env=TA_BIN_NAME`. Panics when the table is missing,
/// so the build fails instead of compiling a wrong name in.
/// Test: `cli::tests::bin_name_is_the_manifest_name`, and
/// `tests/help_exit_code.rs`, which runs the binary by that name.
fn emit_bin_name() {
    // #11733: the `Cargo.toml` rerun rule is `provenance_lines`'s to emit.
    let manifest = std::fs::read_to_string("Cargo.toml")
        .unwrap_or_else(|e| panic!("build.rs: cannot read Cargo.toml: {e}"));
    let name = main_bin_name(&manifest)
        .unwrap_or_else(|| panic!("build.rs: no [[bin]] table with path = \"src/main.rs\""));
    println!("cargo:rustc-env=TA_BIN_NAME={name}");
}

/// The `name` of the `[[bin]]` table whose `path` is `src/main.rs`.
///
/// What: a line scanner over the flat `key = "value"` form this manifest
/// uses for its `[[bin]]` tables; `None` when no table matches.
fn main_bin_name(manifest: &str) -> Option<String> {
    let mut in_bin = false;
    let mut name: Option<String> = None;
    let mut path: Option<String> = None;
    let value = |line: &str, key: &str| -> Option<String> {
        let rest = line.strip_prefix(key)?.trim_start().strip_prefix('=')?;
        Some(rest.trim().trim_matches('"').to_string())
    };
    for raw in manifest.lines().chain(std::iter::once("[end]")) {
        let line = raw.trim();
        if line.starts_with('[') {
            if in_bin && path.as_deref() == Some("src/main.rs") {
                return name;
            }
            in_bin = line == "[[bin]]";
            name = None;
            path = None;
        } else if in_bin {
            if let Some(v) = value(line, "name") {
                name = Some(v);
            } else if let Some(v) = value(line, "path") {
                path = Some(v);
            }
        }
    }
    None
}
