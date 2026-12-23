//! Builds `examples/mcp_fixture_server.rs` for the MCP integration tests.
//!
//! Why: two test binaries spawn the fixture (`mcp_loader_e2e.rs` and
//! `mcp_search_index_env_12813.rs`, #12813), and each `tests/*.rs` file is its
//! own crate, so the builder lives here once and each includes it by `#[path]`.
//! What: [`fixture_binary`] and the [`fixture_profile`] parser it uses.
//! Test: `the_fixture_binary_is_never_stale_relative_to_its_source_7951`,
//! `profile_is_derived_from_both_cargo_layouts_and_rejects_others_11138`.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The fixture server's freshly-built path.
///
/// Why (#7951): `CARGO_BIN_EXE_*` covers `[[bin]]` targets only, and this
/// fixture is deliberately an example so it never ships — so nothing kept it
/// current. `cargo test --test mcp_loader_e2e` builds this target alone and
/// NOT the crate's examples, so the suite ran against whatever copy of
/// `examples/mcp_fixture_server.rs` was compiled last. The crate's other
/// fixtures use `env!("CARGO_BIN_EXE_tcode")`, which cargo rebuilds for every
/// test run; an example has no such variable, so this builds it instead.
/// What: runs `cargo build --example mcp_fixture_server` once per test
/// process, into the same target directory and profile the running test binary
/// came from — so it follows a custom `CARGO_TARGET_DIR` and a `--release` run
/// alike. An absent or unbuildable binary FAILS rather than skipping: a gate
/// that silently does not run is not a gate.
/// Test: `the_fixture_binary_is_never_stale_relative_to_its_source_7951`.
pub fn fixture_binary() -> String {
    static BUILT: OnceLock<String> = OnceLock::new();
    BUILT.get_or_init(build_fixture_binary).clone()
}

/// Derive `(profile_dir, cargo profile)` from a test binary's path.
///
/// Why: `build_fixture_binary` rebuilds the fixture into the profile the test
/// binary came from, and that profile is read off the path.
/// What: legacy layout is `<profile_dir>/deps/<name>-<hash>`.
/// `// #11138: build-dir layout v2` (rust-lang/cargo#16807, rustc 1.100) is
/// `<profile_dir>/build/<crate>/<hash>/out/<name>-<hash>`. `debug` maps to the
/// `dev` profile. Any other shape is an `Err`, never a guessed profile.
/// Test: `profile_is_derived_from_both_cargo_layouts_and_rejects_others_11138`.
pub fn fixture_profile(exe: &Path) -> Result<(PathBuf, String), String> {
    let parent = exe.parent();
    fn dir_name(p: Option<&Path>) -> Option<&str> {
        p.and_then(Path::file_name).and_then(|n| n.to_str())
    }
    let profile_dir = match dir_name(parent) {
        Some("deps") => parent.and_then(Path::parent),
        // #11138: build-dir layout v2
        Some("out") => {
            // out -> <hash> -> <crate> -> build -> <profile_dir>
            let hash = parent.and_then(Path::parent);
            let krate = hash.and_then(Path::parent);
            let build = krate.and_then(Path::parent);
            if dir_name(build) == Some("build") {
                build.and_then(Path::parent)
            } else {
                None
            }
        }
        _ => None,
    };
    let profile_dir = profile_dir
        .filter(|d| d.parent().is_some())
        .ok_or_else(|| {
            format!(
                "unrecognised cargo test-binary layout: {} (expected \
                 `<profile>/deps/<bin>` or `<profile>/build/<crate>/<hash>/out/<bin>`)",
                exe.display()
            )
        })?;
    let profile = match profile_dir.file_name().and_then(|n| n.to_str()) {
        Some("debug") => "dev".to_owned(),
        Some(other) => other.to_owned(),
        None => return Err(format!("no profile directory in {}", exe.display())),
    };
    Ok((profile_dir.to_path_buf(), profile))
}

/// Build the fixture example into this run's own target dir, once.
///
/// Why: the one-time half of [`fixture_binary`], kept separate so the
/// `OnceLock` body stays a single call.
/// What: `target/debug` is the `dev` profile's directory and every other
/// profile directory is named after the profile itself, so the directory the
/// test binary lives in names both the target dir and the profile to rebuild
/// under. Cargo's own build lock serialises this against a concurrent build.
/// Test: `the_fixture_binary_is_never_stale_relative_to_its_source_7951`.
fn build_fixture_binary() -> String {
    let exe = std::env::current_exe().expect("the test binary has a path");
    let (profile_dir, profile) = fixture_profile(&exe).unwrap_or_else(|e| panic!("{e}"));
    let target_dir = profile_dir
        .parent()
        .expect("a profile directory has a parent");

    let output = std::process::Command::new(env!("CARGO"))
        .args(["build", "--example", "mcp_fixture_server", "--profile"])
        .arg(&profile)
        .arg("--manifest-path")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .arg("--target-dir")
        .arg(target_dir)
        .output()
        .expect("`cargo build --example mcp_fixture_server` must run");
    assert!(
        output.status.success(),
        "rebuilding the fixture example failed ({}):\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );

    let path = profile_dir.join("examples").join(format!(
        "mcp_fixture_server{}",
        std::env::consts::EXE_SUFFIX
    ));
    assert!(
        path.exists(),
        "the fixture example is not built at {} even after `cargo build --example`",
        path.display(),
    );
    path.display().to_string()
}
