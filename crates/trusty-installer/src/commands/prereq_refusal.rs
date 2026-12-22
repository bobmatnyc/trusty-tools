//! `tctl install`: one refusal naming every missing prerequisite (#14038).
//!
//! Why: the python3 check (#13349), the tmux gate (#3821) and the git check
//! (#14000) each returned on their own, so a host missing two of them showed
//! one gap, and the user had to fix it and re-run to see the next.
//! What: [`combine`] joins the refusal lines into the one refusal printed;
//! [`gaps_without_installing`] names the tmux and git gaps on a run the
//! python3 check already refused, by lookup only, so nothing is installed.
//! Test: `a_missing_python3_and_tmux_give_one_refusal_naming_both_14038`
//! (the real binary), and `tests` here.

use std::ffi::OsStr;
use std::path::Path;

use super::prereqs::hints::{detect_platform, install_hint_for};

/// The prefix every refusal line starts with.
const PREFIX: &str = "tctl install: ";

/// The binary trusty-mpm's session management needs.
const TMUX: &str = "tmux";

/// Joins refusal lines into the one refusal `tctl install` prints.
///
/// What: `None` for no lines; one line unchanged, so a single gap keeps
/// today's message; two or more become a header counting them, then one
/// `  - ` item per line with its `tctl install: ` prefix dropped.
/// Test: `combine_keeps_one_line_and_lists_several`.
pub fn combine(lines: &[String]) -> Option<String> {
    match lines {
        [] => None,
        [one] => Some(one.clone()),
        many => {
            let mut out = format!(
                "{PREFIX}{} prerequisites are missing; nothing has been installed:",
                many.len()
            );
            for line in many {
                out.push_str("\n  - ");
                out.push_str(line.strip_prefix(PREFIX).unwrap_or(line));
            }
            Some(out)
        }
    }
}

/// The tmux and git refusal lines for a run the python3 check refused.
///
/// Why: running the prerequisite phase would auto-install tmux under
/// `--yes`, and #13349 refuses before any install.
/// What: resolves each binary on `path_var` only, as the python3 check does;
/// tmux gets the platform's manual hint the tmux gate uses.
/// Test: `gaps_name_only_the_missing_binaries`.
pub fn gaps_without_installing(path_var: Option<&OsStr>, cwd: &Path) -> Vec<String> {
    let found = |bin: &str| which::which_in(bin, path_var, cwd).is_ok();
    gaps_with(&found, &|| {
        install_hint_for(TMUX, &detect_platform()).manual_note
    })
}

/// [`gaps_without_installing`] with the lookup and the tmux hint as seams.
fn gaps_with(found: &dyn Fn(&str) -> bool, tmux_hint: &dyn Fn() -> String) -> Vec<String> {
    let mut lines = Vec::new();
    if !found(TMUX) {
        lines.push(format!(
            "{PREFIX}{TMUX} not found on PATH; trusty-mpm's session management needs it; \
             {} Re-run `tctl install` once tmux is available.",
            tmux_hint()
        ));
    }
    if !found(super::git_prereq::GIT) {
        lines.push(super::git_prereq::line());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: a single gap must keep today's message; several must be one
    /// refusal.
    /// What: empty, one line, and three lines through [`combine`].
    /// Test: This is the test.
    #[test]
    fn combine_keeps_one_line_and_lists_several() {
        assert!(combine(&[]).is_none());
        let one = "tctl install: python3 not found on PATH".to_owned();
        assert_eq!(combine(std::slice::from_ref(&one)), Some(one.clone()));
        let many = [
            one,
            "tctl install: tmux x".to_owned(),
            "tctl install: git y".to_owned(),
        ];
        let out = combine(&many).expect("three lines");
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(
            lines,
            [
                "tctl install: 3 prerequisites are missing; nothing has been installed:",
                "  - python3 not found on PATH",
                "  - tmux x",
                "  - git y",
            ]
        );
    }

    /// Why: only a binary the lookup misses may be named.
    /// What: [`gaps_with`] over each present/absent pair of tmux and git.
    /// Test: This is the test.
    #[test]
    fn gaps_name_only_the_missing_binaries() {
        let hint = || "Install tmux: HINT".to_owned();
        assert!(gaps_with(&|_| true, &hint).is_empty());
        let both = gaps_with(&|_| false, &hint);
        assert_eq!(both.len(), 2, "{both:?}");
        assert!(
            both[0].starts_with("tctl install: tmux not found on PATH"),
            "{both:?}"
        );
        assert!(both[0].contains("Install tmux: HINT"), "{both:?}");
        assert_eq!(both[1], super::super::git_prereq::line());
        let tmux_only = gaps_with(&|b| b != TMUX, &hint);
        assert_eq!(tmux_only.len(), 1);
        assert!(tmux_only[0].contains("tmux not found"), "{tmux_only:?}");
        let git_only = gaps_with(&|b| b != "git", &hint);
        assert_eq!(git_only, [super::super::git_prereq::line()]);
    }
}
