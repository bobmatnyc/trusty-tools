//! Privilege-prefix decision for system package-manager installs (#13673).
//!
//! Why: the tmux auto-install hardcoded `sudo apt-get install -y tmux`. As
//! root in a container with no `sudo` binary, that exited 127 and `tctl
//! install` failed with no clear cause.
//! What: [`privilege_for`] maps the effective uid and "is `sudo` on PATH" to a
//! [`Privilege`]; [`privileged_argv`] builds the argv a package-manager
//! command runs with under that privilege, or a [`MissingPrivilege`] error
//! naming the exact command to run as root. Every system package-manager
//! install in this crate goes through these two functions.
//! Test: `tests::root_runs_without_sudo_*`, `tests::non_root_with_sudo_*`,
//! `tests::non_root_without_sudo_*`.

/// How a command that needs root can be run in this process.
///
/// Why: one value carries the whole decision into the pure hint builder.
/// What: `Root` runs the command as is; `Sudo` prefixes `sudo`; `Unavailable`
/// means neither root nor `sudo`, so the command cannot run.
/// Test: `tests::privilege_for_*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Privilege {
    /// The effective uid is 0: run the command directly.
    Root,
    /// Not root, `sudo` is on PATH: prefix the command with `sudo`.
    Sudo,
    /// Not root and no `sudo` on PATH: the command cannot be run.
    Unavailable,
}

/// A root-only command that cannot run: not root, and no `sudo` on PATH.
///
/// Why: the operator needs the missing privilege and the exact command, not
/// a shell's `sudo: not found`.
/// What: carries the unprefixed command; `Display` names both.
/// Test: `tests::non_root_without_sudo_fails_with_clear_message`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "installing this needs root privileges, but tctl is not running as root and \
     `sudo` is not on PATH; run `{command}` as root"
)]
pub struct MissingPrivilege {
    /// The command to run as root, with no `sudo` prefix.
    pub command: String,
}

/// Decide the privilege route from the effective uid and `sudo` presence.
///
/// Why: a pure function lets tests cover root and non-root without being root.
/// What: `Some(0)` is [`Privilege::Root`] whether or not `sudo` exists; any
/// other uid, or `None` (no uid on this platform), is [`Privilege::Sudo`] when
/// `sudo_on_path`, else [`Privilege::Unavailable`].
/// Test: `tests::privilege_for_root_ignores_sudo`,
/// `tests::privilege_for_non_root_depends_on_sudo`.
pub fn privilege_for(euid: Option<u32>, sudo_on_path: bool) -> Privilege {
    match (euid, sudo_on_path) {
        (Some(0), _) => Privilege::Root,
        (_, true) => Privilege::Sudo,
        (_, false) => Privilege::Unavailable,
    }
}

/// Probe this process's privilege route.
///
/// Why: the one side-effecting read behind [`privilege_for`].
/// What: reads the effective uid through the crate's existing `geteuid`
/// wrapper and probes PATH for `sudo`.
/// Test: side-effecting; the decision is covered by `tests::privilege_for_*`.
pub fn detect_privilege() -> Privilege {
    let euid = crate::commands::ensure::root_guard::effective_uid();
    privilege_for(euid, which::which("sudo").is_ok())
}

/// Build the argv for a root-only `command` under `privilege`.
///
/// Why: the single place that decides whether a package-manager install gets
/// a `sudo` prefix, so no caller hardcodes one (#13673).
/// What: `Root` returns `command` unchanged; `Sudo` returns `sudo` followed by
/// `command`; `Unavailable` returns [`MissingPrivilege`] carrying `command`
/// joined with spaces.
/// Test: `tests::root_runs_without_sudo_whether_or_not_sudo_exists`,
/// `tests::non_root_with_sudo_prefixes_sudo`,
/// `tests::non_root_without_sudo_fails_with_clear_message`.
pub fn privileged_argv(
    privilege: Privilege,
    command: &[&str],
) -> Result<Vec<String>, MissingPrivilege> {
    let plain = command.iter().map(|s| (*s).to_owned());
    match privilege {
        Privilege::Root => Ok(plain.collect()),
        Privilege::Sudo => Ok(std::iter::once("sudo".to_owned()).chain(plain).collect()),
        Privilege::Unavailable => Err(MissingPrivilege {
            command: command.join(" "),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const APT: &[&str] = &["apt-get", "install", "-y", "tmux"];

    /// Why: #13673 — root must never be routed through `sudo`.
    /// What: uid 0 is `Root` with and without `sudo` on PATH.
    /// Test: this test.
    #[test]
    fn privilege_for_root_ignores_sudo() {
        assert_eq!(privilege_for(Some(0), true), Privilege::Root);
        assert_eq!(privilege_for(Some(0), false), Privilege::Root);
    }

    /// Why: a non-root process may only use `sudo` when it exists.
    /// What: uid 1000 and no-uid map to `Sudo` or `Unavailable` by PATH.
    /// Test: this test.
    #[test]
    fn privilege_for_non_root_depends_on_sudo() {
        assert_eq!(privilege_for(Some(1000), true), Privilege::Sudo);
        assert_eq!(privilege_for(Some(1000), false), Privilege::Unavailable);
        assert_eq!(privilege_for(None, true), Privilege::Sudo);
        assert_eq!(privilege_for(None, false), Privilege::Unavailable);
    }

    /// Why: #13673 acceptance 1 — as root the argv carries no `sudo`.
    /// What: exact argv for uid 0 with and without `sudo` on PATH.
    /// Test: this test.
    #[test]
    fn root_runs_without_sudo_whether_or_not_sudo_exists() {
        for sudo_on_path in [true, false] {
            let argv = privileged_argv(privilege_for(Some(0), sudo_on_path), APT);
            assert_eq!(
                argv,
                Ok(vec![
                    "apt-get".to_owned(),
                    "install".to_owned(),
                    "-y".to_owned(),
                    "tmux".to_owned()
                ])
            );
        }
    }

    /// Why: #13673 acceptance 3 — non-root with `sudo` is unchanged.
    /// What: exact argv is `sudo` then the command.
    /// Test: this test.
    #[test]
    fn non_root_with_sudo_prefixes_sudo() {
        let argv = privileged_argv(privilege_for(Some(1000), true), APT);
        assert_eq!(
            argv,
            Ok(vec![
                "sudo".to_owned(),
                "apt-get".to_owned(),
                "install".to_owned(),
                "-y".to_owned(),
                "tmux".to_owned()
            ])
        );
    }

    /// Why: #13673 acceptance 2 — no `sudo` exec, a message naming the
    /// missing privilege and the exact manual command instead.
    /// What: asserts the error and its full `Display` text.
    /// Test: this test.
    #[test]
    fn non_root_without_sudo_fails_with_clear_message() {
        let err = privileged_argv(privilege_for(Some(1000), false), APT)
            .expect_err("no root and no sudo must not build an argv");
        assert_eq!(
            err,
            MissingPrivilege {
                command: "apt-get install -y tmux".to_owned()
            }
        );
        assert_eq!(
            err.to_string(),
            "installing this needs root privileges, but tctl is not running as root \
             and `sudo` is not on PATH; run `apt-get install -y tmux` as root"
        );
    }
}
