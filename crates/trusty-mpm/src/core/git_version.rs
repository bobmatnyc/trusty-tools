//! The notice for a git that is too old for one of tm's options.
//!
//! Why: tm passes `safe.bareRepository` with its git calls. A git below 2.38
//! ignores the key without a word, so the user must hear it from tm.
//! What: [`notice`] asks git for its version and answers the text to show, or
//! `None`. It never stops anything.
//! Test: this file's `tests` module.

/// The first version, as (major, minor), that knows the option.
const NEEDED: (u32, u32) = (2, 38);

/// (major, minor) out of `git version 2.39.5 (Apple Git-154)`.
///
/// Test: `a_version_line_is_read_and_compared`.
fn parse(line: &str) -> Option<(u32, u32)> {
    let version = line.trim().strip_prefix("git version ")?;
    let mut parts = version.split(|c: char| !c.is_ascii_digit());
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// The text for the version `line`; `None` when git is new enough or the line
/// is not readable.
///
/// Test: `a_version_line_is_read_and_compared`.
fn notice_for(line: &str) -> Option<String> {
    let found = parse(line)?;
    (found < NEEDED).then(|| {
        format!(
            "git {}.{} is older than {}.{} and ignores the option safe.bareRepository. \
             tm passes that option to keep git out of repositories nobody named, so this \
             protection has no effect here. tm goes on working; update git to get it.",
            found.0, found.1, NEEDED.0, NEEDED.1
        )
    })
}

/// The text to show when the installed git is too old, else `None`.
///
/// What: one `git --version`, bounded in time. A git that is missing, stalls or
/// answers something else gives `None`: other checks report those.
/// Test: the decision is `a_version_line_is_read_and_compared`.
pub fn notice() -> Option<String> {
    let mut cmd = trusty_common::git::command();
    cmd.arg("--version");
    let out = trusty_common::git::output_bounded(cmd, trusty_common::git::PROBE_TIMEOUT).ok()?;
    notice_for(&String::from_utf8_lossy(&out.stdout))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_line_is_read_and_compared() {
        for (line, too_old) in [
            ("git version 2.37.9\n", true),
            ("git version 1.99.0", true),
            ("git version 2.38.0", false),
            ("git version 2.39.5 (Apple Git-154)", false),
            ("git version 2.45.1.windows.1", false),
            ("git version 3.0", false),
            ("git version 2", false),
            ("", false),
            ("something else", false),
        ] {
            assert_eq!(notice_for(line).is_some(), too_old, "{line:?}");
        }
        let text = notice_for("git version 2.25.1").expect("too old");
        assert!(text.contains("2.25") && text.contains("2.38"), "{text}");
        assert!(text.contains("no effect"), "{text}");
    }
}
