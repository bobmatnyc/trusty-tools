//! External prerequisite validation for `trusty-installer install`.
//!
//! Why: Several trusty-* tools require external binaries that `cargo install`
//! will not pull in. Probing before install lets the operator fix the environment
//! before a half-installed stack produces confusing runtime errors.
//!
//! What: Defines the prerequisite table (`PREREQS`), the `check_and_warn` /
//! `check_and_warn_real` compatibility functions (for callers that only need a
//! simple presence check), and re-exports the focused sub-modules:
//! - `detect` — binary detection + version query (extra-path fallback for claude).
//! - `hints` — platform/pkg-mgr detection and OS-specific install-command selection.
//! - `phase` — full check-confirm-offer-install-reverify phase orchestration.
//! - `privilege` — the root/`sudo` prefix decision for package-manager installs.
//! - `exec_heartbeat` — captured, heartbeat-emitting command execution for
//!   long-running auto-install commands (#3821).
//!
//! Test: `tests` validates the legacy `check_and_warn` relevance filtering and
//! missing-tool detection; new sub-module tests live in their respective files.

pub mod detect;
pub mod exec_heartbeat;
pub mod hints;
pub mod phase;
pub mod privilege; // #13673
#[cfg(test)]
mod remote_script_tests; // #12473
#[cfg(test)]
mod root_sudo_tests; // #13673

use crate::commands::progress_ui::narrator;

/// A single external prerequisite.
///
/// Why: Bundles the binary name, description, affected crates, and install hint
/// so the check loop is data-driven and adding a new prereq is a one-liner.
///
/// What: `binary` is the executable name probed with the checker; `required_for`
/// is the human label; `affects` is the set of stable-set crate/binary names
/// this prereq gates; `hint` is the legacy install guidance emitted when missing
/// (the richer `phase` module uses `hints::install_hint_for` instead).
///
/// Test: Used by `PREREQS` table and `check_and_warn`.
pub struct Prereq {
    /// The binary to look up (e.g. "tmux").
    pub binary: &'static str,
    /// Human-readable label for what this binary is needed for.
    pub required_for: &'static str,
    /// Stable-set crate or binary names that need this prerequisite.
    pub affects: &'static [&'static str],
    /// Install guidance printed when the binary is missing (legacy path).
    pub hint: &'static str,
}

/// A missing prerequisite returned by `check_and_warn`.
///
/// Why: Callers may want to block on some missing tools (trusty-mpm → tmux)
/// while only warning for others; returning a typed list lets the caller decide.
///
/// What: Holds the `binary` name, the static `hint` string, and an optional
/// `detail` — the ACTUAL captured error from a failed auto-install attempt
/// (e.g. brew's stderr), kept distinct from `hint` so a `--json` consumer
/// never has to guess whether "Homebrew required" is the real cause or just
/// the generic fallback text (#3821 finding 2: a failed `brew install tmux`
/// attempt — network/disk/permissions — was silently losing this detail in
/// `--json` mode, leaving only the static hint).
///
/// Test: `tests::check_returns_missing_for_injected_absent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Missing {
    /// The missing binary name.
    pub binary: String,
    /// Install guidance for the missing binary.
    pub hint: String,
    /// The captured error from a failed auto-install attempt, when one was
    /// actually made (`None` when no auto-install was even possible, e.g.
    /// no package manager was detected).
    pub detail: Option<String>,
}

/// The canonical prerequisite table.
///
/// Why: Data-driven table means adding a new prereq requires no code changes
/// in the check logic — just a new entry here.
///
/// What: Four prereqs — `claude` (Claude Code / claude-mpm), `git` (project
/// operations), `tmux` (trusty-mpm session management), and `rtk` (the binary
/// `tm compress` shells out to; #7311).
///
/// Test: `tests::prereq_table_has_expected_entries`,
/// `tests::rtk_prereq_hint_forbids_rtk_init`.
pub const PREREQS: &[Prereq] = &[
    Prereq {
        binary: "claude",
        required_for: "Claude Code (claude-mpm)",
        affects: &["trusty-mpm"],
        hint: "Install Claude Code: https://claude.ai/download",
    },
    Prereq {
        binary: "git",
        required_for: "project operations",
        affects: &[
            "trusty-search",
            "trusty-memory",
            "trusty-analyze",
            "trusty-review",
            "tga",
            "trusty-console",
            "trusty-mpm",
        ],
        hint: "Install git: https://git-scm.com/downloads",
    },
    Prereq {
        binary: "tmux",
        required_for: "trusty-mpm session management",
        affects: &["trusty-mpm"],
        hint: "Install tmux: `brew install tmux` (macOS) or `apt install tmux` (Debian/Ubuntu)",
    },
    // #7311: rtk is an install dependency; never run rtk init.
    Prereq {
        binary: "rtk",
        required_for: "tm compress (falls back to a slower native compressor without it)",
        affects: &["trusty-mpm"],
        hint: "install with `brew install rtk`; do not run `rtk init`, tm invokes rtk directly",
    },
];

/// Check for missing prerequisites relevant to the selected crates.
///
/// Why: Only check prerequisites actually needed by the selected members — no
/// false positives for tools the user hasn't installed (and doesn't need) yet.
///
/// What: For each entry in `PREREQS`, checks if any selected crate/binary name
/// appears in the prereq's `affects` list; if so, runs `check_fn` to probe
/// for the binary. Returns a `Vec<Missing>` for absent tools. Emits a warning
/// line to stderr for each missing tool (suppressed under `--json` if `json` is
/// true — the raw missing list is returned for the caller to format).
///
/// Test: `tests::check_filters_by_selection`, `tests::check_returns_missing_for_injected_absent`,
/// `tests::check_no_warn_for_unrelated`.
pub fn check_and_warn(
    selected: &[String],
    json: bool,
    check_fn: impl Fn(&str) -> bool,
) -> Vec<Missing> {
    let narr = narrator(json);
    let mut missing = Vec::new();
    for prereq in PREREQS {
        let relevant = prereq
            .affects
            .iter()
            .any(|affected| selected.iter().any(|s| s == affected));
        if !relevant {
            continue;
        }
        if !check_fn(prereq.binary) {
            let m = Missing {
                binary: prereq.binary.to_owned(),
                hint: prereq.hint.to_owned(),
                detail: None,
            };
            if !json {
                let _ = narr.info(&format!(
                    "warning: `{}` not found on PATH (needed for {}). {}",
                    prereq.binary, prereq.required_for, prereq.hint
                ));
            }
            missing.push(m);
        }
    }
    missing
}

/// Convenience wrapper using real `which::which` as the checker.
///
/// Why: Production code calls this; tests inject a fake checker via
/// `check_and_warn` directly.
///
/// What: Calls `check_and_warn` with `which::which` as the probe function,
/// returning the missing list.
///
/// Test: Exercised indirectly by `install::run` integration path; unit tests
/// use `check_and_warn` with a fake checker.
pub fn check_and_warn_real(selected: &[String], json: bool) -> Vec<Missing> {
    check_and_warn(selected, json, |bin| which::which(bin).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: The table must contain entries for claude, git, tmux, and rtk.
    /// What: Asserts all four binary names are present.
    /// Test: This is the test.
    #[test]
    fn prereq_table_has_expected_entries() {
        let binaries: Vec<&str> = PREREQS.iter().map(|p| p.binary).collect();
        assert!(binaries.contains(&"claude"), "claude prereq missing");
        assert!(binaries.contains(&"git"), "git prereq missing");
        assert!(binaries.contains(&"tmux"), "tmux prereq missing");
        assert!(binaries.contains(&"rtk"), "rtk prereq missing");
    }

    /// Why: An absent rtk must surface with its own remediation — mirrors
    /// `check_returns_missing_for_injected_absent` for the tmux row.
    /// What: Selects "trusty-mpm"; fake checker reports every binary present
    /// except rtk; asserts rtk appears in the missing list with the install
    /// command in its hint.
    /// Test: This is the test.
    // #7311: rtk is an install dependency; never run rtk init.
    #[test]
    fn check_returns_missing_for_absent_rtk() {
        let selected = vec!["trusty-mpm".to_owned()];
        let missing = check_and_warn(&selected, true, |bin| bin != "rtk");
        let rtk_miss = missing.iter().find(|m| m.binary == "rtk");
        assert!(rtk_miss.is_some(), "rtk should be missing");
        assert!(
            rtk_miss.unwrap().hint.contains("brew install rtk"),
            "hint should name the install command"
        );
    }

    /// Why: rtk gates trusty-mpm only, so a tga-only install must not report it.
    /// What: Selects "tga" with an always-absent checker; asserts rtk is not in
    /// the missing list.
    /// Test: This is the test.
    #[test]
    fn check_skips_rtk_for_unrelated_selection() {
        let missing = check_and_warn(&["tga".to_owned()], true, |_| false);
        let binaries: Vec<&str> = missing.iter().map(|m| m.binary.as_str()).collect();
        assert!(
            !binaries.contains(&"rtk"),
            "rtk should not be checked for a tga-only install"
        );
    }

    /// Why: `rtk init` / `rtk init -g` install a competing PreToolUse Bash hook.
    /// The prereq hint is one of the two places an operator reads about rtk, so
    /// it must forbid them rather than leave the operator to find them.
    /// What: Asserts the rtk row's hint carries the prohibition exactly once.
    /// Test: This is the test.
    // #7311: rtk is an install dependency; never run rtk init.
    #[test]
    fn rtk_prereq_hint_forbids_rtk_init() {
        let rtk = PREREQS
            .iter()
            .find(|p| p.binary == "rtk")
            .expect("rtk prereq row");
        assert!(
            rtk.hint.contains("do not run `rtk init`"),
            "hint must forbid `rtk init`: {}",
            rtk.hint
        );
        assert_eq!(
            rtk.hint.matches("rtk init").count(),
            1,
            "only the prohibition may name `rtk init`: {}",
            rtk.hint
        );
    }

    /// Why: Only prereqs for selected crates should be checked.
    /// What: Selects only "tga" (no mpm); asserts tmux and claude are NOT in the
    /// missing list even when the fake checker says everything is absent.
    /// Test: This is the test.
    #[test]
    fn check_filters_by_selection() {
        let selected = vec!["tga".to_owned()];
        // Fake checker: always says binary is absent.
        let missing = check_and_warn(&selected, true, |_| false);
        // git affects tga, but tmux and claude do not.
        let binaries: Vec<&str> = missing.iter().map(|m| m.binary.as_str()).collect();
        assert!(
            !binaries.contains(&"tmux"),
            "tmux should not be checked for tga-only install"
        );
        assert!(
            !binaries.contains(&"claude"),
            "claude should not be checked for tga-only install"
        );
        // git SHOULD appear since it affects tga.
        assert!(
            binaries.contains(&"git"),
            "git should be flagged as missing"
        );
    }

    /// Why: When a relevant binary is absent, it must appear in the returned list.
    /// What: Selects "trusty-mpm"; fake checker says tmux is absent; asserts tmux
    /// appears in the missing list with the correct hint.
    /// Test: This is the test.
    #[test]
    fn check_returns_missing_for_injected_absent() {
        let selected = vec!["trusty-mpm".to_owned()];
        let missing = check_and_warn(&selected, true, |bin| bin != "tmux");
        let tmux_miss = missing.iter().find(|m| m.binary == "tmux");
        assert!(tmux_miss.is_some(), "tmux should be missing");
        assert!(
            tmux_miss.unwrap().hint.contains("tmux"),
            "hint should mention tmux"
        );
    }

    /// Why: When all binaries are present, no missing list is returned.
    /// What: Fake checker always returns true; asserts empty missing list.
    /// Test: This is the test.
    #[test]
    fn check_no_missing_when_all_present() {
        let selected = vec!["trusty-mpm".to_owned(), "trusty-search".to_owned()];
        let missing = check_and_warn(&selected, true, |_| true);
        assert!(missing.is_empty());
    }

    /// Why: An empty selection should produce no warnings (nothing to check).
    /// What: Passes empty selection with always-absent checker; asserts empty result.
    /// Test: This is the test.
    #[test]
    fn check_empty_selection_no_warnings() {
        let selected: Vec<String> = vec![];
        let missing = check_and_warn(&selected, true, |_| false);
        assert!(missing.is_empty());
    }
}
