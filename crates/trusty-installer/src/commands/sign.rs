//! `tctl sign <target>` — standalone Developer-ID signing entry point (#2558).
//!
//! Why: `tctl install` already signs `trusty-search`/`trusty-embedderd` and
//! (since #2558's scope extension) `trusty-mpm` as a fail-soft post-install
//! hook (`macos_signing::post_install_search` / `post_install_mpm`), but an
//! operator who just built a binary from local source (`cargo install --path`)
//! or wants to (re-)sign an already-installed binary without a full `tctl
//! install` run needs a direct, HARD-failing entry point — this is that
//! command. `scripts/install-trusty-search-signed.sh` shells out to it instead
//! of duplicating the `codesign`/`security find-identity` invocations in bash,
//! which is exactly the drift #2558 exists to close.
//!
//! What: Resolves the install directory — #4964: the canonical
//! `$CARGO_HOME/bin` when it holds the set's binaries, otherwise the prebuilt
//! downloader's `~/.local/bin`, so this command and the automatic post-install
//! hook sign the same files — then delegates to
//! `macos_signing::sign_set_strict` for the
//! requested target. Prints cert-setup guidance and returns a non-zero exit
//! code when no Developer ID certificate is available or signing/verification
//! fails; prints a success note and returns 0 otherwise. On non-macOS: prints
//! a no-op notice and returns 0 (codesign/TCC are Apple-specific).
//!
//! Test: `tests::run_unknown_target_is_error` covers the shared error path
//! cross-platform (unknown target name); `tests::run_known_target_is_noop_on_non_macos`
//! (compiled and run only on non-macOS hosts — this workspace's CI runs on
//! `ubuntu-latest`) covers the no-op path end to end; the macOS signing path
//! itself is side-effecting (real `codesign`) and validated manually.

use std::path::PathBuf;

use super::macos_signing;

/// Handle `tctl sign <target>` (target: `trusty-search`, `trusty-mpm`, or
/// `trusty-agents` — #4277).
///
/// Why: The CLI-facing entry point for standalone Developer-ID signing,
/// separate from the fail-soft hooks `commands::install` runs automatically.
///
/// What: Validates `target` against `macos_signing::binaries_for_set`
/// (non-empty = known), resolves `dir` (or the default cargo bin dir), and on
/// macOS calls `sign_set_strict`. `verbose` (#2939) is forwarded to the macOS
/// path, printing the raw identity-probe output and selected identity to
/// stderr — a diagnostic aid for "no identity found" failures despite a valid
/// keychain cert. Returns the process exit code: `0` on success, `1` on a
/// signing/verification/no-cert failure, `2` for an unknown target. On
/// non-macOS this is always a `0` no-op.
///
/// Test: `tests::run_unknown_target_is_error`.
pub fn run(target: &str, dir: Option<PathBuf>, json: bool, verbose: bool) -> i32 {
    if macos_signing::binaries_for_set(target).is_empty() {
        eprintln!(
            "tctl sign: unknown target '{target}' (expected 'trusty-search', 'trusty-mpm', or 'trusty-agents')"
        );
        return 2;
    }

    #[cfg(target_os = "macos")]
    {
        run_macos(target, dir, json, verbose)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (dir, json, verbose);
        eprintln!("tctl sign: macOS-only (codesign/TCC are Apple-specific) — no-op.");
        0
    }
}

/// The macOS signing path, separated so it can hold `#[cfg(target_os =
/// "macos")]` cleanly without splitting `run`'s argument validation.
///
/// Why: Keeps the always-available "unknown target" check in `run` shared
/// across platforms while isolating the real `codesign` interaction.
///
/// What: Resolves the install dir, calls `sign_set_strict` (forwarding
/// `verbose`), and maps the result to an exit code + human message
/// (cert-setup guidance on failure, success note otherwise).
///
/// Test: Side-effecting (real `codesign`); not invoked in the test suite.
#[cfg(target_os = "macos")]
fn run_macos(target: &str, dir: Option<PathBuf>, json: bool, verbose: bool) -> i32 {
    // #4964: with no explicit --dir, follow the binary rather than assuming the
    // cargo dir, so `tctl sign` and the post-install hook agree.
    let install_dir = dir.unwrap_or_else(|| default_bin_dir(target));

    match macos_signing::sign_set_strict(&install_dir, target, verbose) {
        Ok(signed) => {
            if !json {
                for path in &signed {
                    eprintln!("tctl sign: signed and verified {}", path.display());
                }
                eprintln!(
                    "{target}: signed with Developer ID. The macOS grant will persist across \
                     all future reinstalls."
                );
            }
            0
        }
        // PR #2657 review (MEDIUM): match on the typed `SignSetError` variant
        // instead of substring-matching `e.to_string()` — brittle against any
        // future wording change to the error message.
        Err(macos_signing::SignSetError::NoCertificate) => {
            if !json {
                eprintln!("{}", macos_signing::cert_setup_guidance(target));
            }
            1
        }
        Err(e) => {
            if !json {
                eprintln!("tctl sign: {e}");
            }
            1
        }
    }
}

/// Where to sign when the operator passes no `--dir`.
///
/// Why (#4964): `tctl sign` defaulted unconditionally to the cargo bin dir
/// while the automatic post-install hook signs wherever the installer actually
/// placed the binary (`~/.local/bin` on the prebuilt path). On a machine
/// installed by `tctl install` / `install.sh`, `tctl sign trusty-search` then
/// failed with "no binaries found in ~/.cargo/bin" for binaries that were
/// sitting one directory over. Following the BINARY instead of a fixed guess
/// makes the two agree without moving where anything is installed.
///
/// What: returns the first of [`candidate_sign_dirs`] that actually contains
/// the set's first binary, falling back to the canonical cargo bin dir when
/// none does (preserving the previous default and its error message). The
/// cargo dir is probed FIRST, so a host that already signed successfully keeps
/// signing exactly the same files.
///
/// Test: `tests::sign_dir_prefers_the_directory_holding_the_binary`,
/// `tests::sign_dir_falls_back_to_the_canonical_dir`.
#[cfg(target_os = "macos")]
fn default_bin_dir(target: &str) -> PathBuf {
    let dirs = candidate_sign_dirs();
    let primary = macos_signing::binaries_for_set(target).first().copied();
    resolve_sign_dir(&dirs, primary)
}

/// The ordered directories `tctl sign` will look in for a set's binaries.
///
/// Why (#4964): the two install destinations that exist until Phase 3 lands —
/// the canonical `$CARGO_HOME/bin` and the prebuilt downloader's
/// `~/.local/bin`. Listing them here, cargo first, keeps the existing default
/// as the winner whenever it holds the binary.
/// What: `canonical_bin_dir()` then `download::default_install_dir()`,
/// de-duplicated, with `/usr/local/bin` as the last-resort entry when neither
/// resolves.
/// Test: covered via `default_bin_dir`'s tests.
#[cfg(target_os = "macos")]
fn candidate_sign_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for d in [
        trusty_common::update::canonical_bin_dir(),
        crate::download::default_install_dir(),
    ]
    .into_iter()
    .flatten()
    {
        if !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    if dirs.is_empty() {
        dirs.push(PathBuf::from("/usr/local/bin"));
    }
    dirs
}

/// Pick the signing directory from an ordered candidate list.
///
/// Why: extracted as a pure function over already-resolved paths so the
/// follow-the-binary rule is unit-testable against tempdirs, with no
/// `CARGO_HOME` mutation and no dependency on what the host has installed.
/// What: the first candidate containing `primary` (when `primary` is known),
/// else the first candidate. Never returns `None` — a caller always needs a
/// directory to report in its "no binaries found" error.
/// Test: `tests::sign_dir_prefers_the_directory_holding_the_binary`,
/// `tests::sign_dir_falls_back_to_the_canonical_dir`.
///
/// #4964: its only non-test caller is [`default_bin_dir`], which is macOS-only,
/// so a Linux `lib`/`bin` compile sees it as dead code and CI's
/// `cargo clippy --workspace --all-targets -- -D warnings` fails. `allow` on
/// non-macOS rather than `#[cfg(target_os = "macos")]`, so the two pure tests
/// below still run on the CI platform.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn resolve_sign_dir(candidates: &[PathBuf], primary: Option<&str>) -> PathBuf {
    let first = candidates
        .first()
        .cloned()
        .unwrap_or_else(|| PathBuf::from("/usr/local/bin"));
    let Some(primary) = primary else {
        return first;
    };
    candidates
        .iter()
        .find(|d| d.join(primary).exists())
        .cloned()
        .unwrap_or(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: An unrecognised target must be a clean, cross-platform error (exit
    /// 2), not a signing attempt.
    /// What: Calls `run` with a bogus target; asserts exit 2.
    /// Test: This is the test.
    #[test]
    fn run_unknown_target_is_error() {
        let code = run("not-a-real-target", None, true, false);
        assert_eq!(code, 2);
    }

    /// Why: PR #2657 review (LOW) — the non-macOS no-op path (codesign/TCC are
    /// Apple-specific) must be exercised end to end, not just asserted by
    /// inspection. This workspace's CI runs on `ubuntu-latest`, so this test
    /// actually executes there; on a macOS dev machine it is compiled out
    /// (`run` takes the `run_macos` branch instead, which is validated
    /// manually — see the module doc comment).
    /// What: A known target (`trusty-search`) on a non-macOS host returns exit
    /// 0 without ever reaching the macOS-only `codesign` invocation (that code
    /// path is not even compiled into this binary on non-macOS).
    /// Test: This is the test.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn run_known_target_is_noop_on_non_macos() {
        let code = run("trusty-search", None, false, false);
        assert_eq!(code, 0);
    }

    /// Why (#4964): `tctl sign` defaulted to the cargo bin dir while the
    /// post-install hook signs where the installer actually wrote — so on a
    /// `tctl install`-provisioned host, `tctl sign trusty-search` looked in
    /// `~/.cargo/bin`, found nothing, and errored `NoBinariesFound` for
    /// binaries sitting in `~/.local/bin`. Following the binary is the fix, and
    /// it must not disturb the cargo-first preference: a host that has the
    /// binary in BOTH keeps signing the cargo copy exactly as before.
    /// What: with the binary only in the second candidate, that directory is
    /// chosen; with it in both, the first (cargo) candidate still wins.
    /// Test: this is the test.
    #[test]
    fn sign_dir_prefers_the_directory_holding_the_binary() {
        let root = tempfile::Builder::new()
            .prefix("tctl-sign-4964-")
            .tempdir()
            .expect("tempdir");
        let cargo_bin = root.path().join("cargo/bin");
        let local_bin = root.path().join("local/bin");
        std::fs::create_dir_all(&cargo_bin).expect("mkdir cargo");
        std::fs::create_dir_all(&local_bin).expect("mkdir local");
        let candidates = vec![cargo_bin.clone(), local_bin.clone()];

        std::fs::write(local_bin.join("trusty-search"), b"placed").expect("write");
        assert_eq!(
            resolve_sign_dir(&candidates, Some("trusty-search")),
            local_bin,
            "signing must follow the binary into the downloader's directory"
        );

        std::fs::write(cargo_bin.join("trusty-search"), b"placed").expect("write");
        assert_eq!(
            resolve_sign_dir(&candidates, Some("trusty-search")),
            cargo_bin,
            "when both hold the binary the canonical cargo dir still wins"
        );
    }

    /// Why: when the binary is nowhere to be found the command must still name
    /// a concrete directory in its "no binaries found" error — the same one it
    /// named before #4964.
    /// What: an absent binary, and an unknown primary, both resolve to the
    /// first (canonical) candidate.
    /// Test: this is the test.
    #[test]
    fn sign_dir_falls_back_to_the_canonical_dir() {
        let candidates = vec![PathBuf::from("/x/cargo/bin"), PathBuf::from("/x/local/bin")];
        assert_eq!(
            resolve_sign_dir(&candidates, Some("nowhere-to-be-found")),
            PathBuf::from("/x/cargo/bin")
        );
        assert_eq!(
            resolve_sign_dir(&candidates, None),
            PathBuf::from("/x/cargo/bin")
        );
    }
}
