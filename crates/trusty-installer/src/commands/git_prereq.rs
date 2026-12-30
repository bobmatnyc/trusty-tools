//! `tctl install`: refuse before placement when the Architect setup would
//! need a git the host lacks (#14000).
//!
//! Why: `tm fleet init --no-launch` runs `git init` for the Architect's
//! project directory. On a host without git the install placed every binary
//! and then failed in that step, exit 1. The prerequisite table lists git as
//! warn-only, so nothing stopped the run.
//! What: [`refusal`] reads the prerequisite phase's still-missing list. The
//! phase has no auto-install command for git (`install_hint_for("git")`
//! returns `auto_cmd: None`), but it may have installed tmux, claude or rtk
//! before the refusal. It returns the one refusal line only on runs that reach
//! `tm fleet init`, the same condition as the python3 check
//! ([`super::python_prereq::required`]).
//! Test: `git_prereq_14000.rs` (the real binary), and `tests` here.

use super::prereqs::Missing;

/// The binary `tm fleet init` runs.
pub const GIT: &str = "git";

/// The refusal line when git is still missing after the prerequisite phase.
///
/// Why: see the module doc.
/// What: `None` unless `required` is true and `still_missing` names [`GIT`];
/// then one line, prefixed `tctl install:`, naming git and how to install it.
/// Test: `refuses_only_when_required_and_git_is_still_missing`,
/// `a_missing_git_stops_tctl_install_before_anything_is_placed_14000`.
pub fn refusal(required: bool, still_missing: &[Missing]) -> Option<String> {
    if !required || !still_missing.iter().any(|m| m.binary == GIT) {
        return None;
    }
    Some(line())
}

/// The one git refusal line, shared with the combined refusal (#14038).
///
/// Test: `refuses_only_when_required_and_git_is_still_missing`.
pub fn line() -> String {
    format!(
        "tctl install: {GIT} not found on PATH; trusty-mpm's Architect setup \
         (`tm fleet init`) runs `git init`; install git (e.g. `apt-get install git` or \
         `brew install git`) and re-run `tctl install`; no trusty binaries were installed"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn missing(binary: &str) -> Missing {
        Missing {
            binary: binary.to_owned(),
            hint: String::new(),
            detail: None,
        }
    }

    /// Why: a run that never reaches `tm fleet init`, or one where git is
    /// present, must not be refused.
    /// What: the truth table of [`refusal`] over `required` and the list.
    /// Test: This is the test.
    #[test]
    fn refuses_only_when_required_and_git_is_still_missing() {
        let git = [missing("git")];
        let tmux = [missing("tmux")];
        let line = refusal(true, &git).expect("git missing and required");
        assert!(
            line.starts_with("tctl install: git not found on PATH"),
            "{line}"
        );
        assert!(line.contains("apt-get install git"), "{line}");
        assert_eq!(line.lines().count(), 1, "{line}");
        assert!(refusal(false, &git).is_none());
        assert!(refusal(true, &tmux).is_none());
        assert!(refusal(true, &[]).is_none());
    }
}
