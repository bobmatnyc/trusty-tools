//! tm's own sends into the Architect's session leave copy mode first (#14264).
//!
//! Why: `session_send` can type into the Architect's session. In a pane that
//! is scrolled up (copy mode) `send-keys` runs the text as copy-mode commands:
//! it opens tmux prompts and the message is lost. The scope is the Architect
//! only; tm's sends to other sessions keep their argv.
//! What: [`argv`] is [`tmux_argv`] with `copy-mode -q -t T ;` in front of a
//! `send-keys` to an Architect session, in one tmux call. An Architect
//! session is [`DEFAULT_ARCHITECT_SESSION`] or any name a launch sidecar
//! records ([`recorded_session_names`], `tm fleet init --session`). A text
//! that ends in `;` gets `\;`, or tmux would drop it. Sidecars that do not
//! read fail closed: every send then leaves copy mode first.
//! Test: `only_a_send_to_the_architect_leaves_copy_mode_first`,
//! `a_send_to_a_recorded_architect_session_leaves_copy_mode_first_14264`,
//! `an_unreadable_sidecar_keeps_copy_mode_handling_14264`.

use std::path::{Path, PathBuf};

use crate::core::architect_session::{DEFAULT_ARCHITECT_SESSION, recorded_session_names};
use crate::core::tmux::{TmuxCommand, tmux_argv};

/// The argv tm spawns for `cmd`; see the module doc.
pub(crate) fn argv(cmd: &TmuxCommand) -> Vec<String> {
    argv_at(cmd, host_root().as_deref())
}

/// The framework root whose launch sidecars name the Architect's session.
///
/// What: [`root_under`] of the home directory. The lib's own unit tests get
/// `None`, so none reads the operator's real state.
fn host_root() -> Option<PathBuf> {
    #[cfg(test)]
    return None;
    #[cfg(not(test))]
    root_under(dirs::home_dir())
}

/// `~/.trusty-mpm` (under the configured config dir) of an absolute `home`,
/// else `None`.
///
/// Test: `the_host_root_is_the_framework_root_of_an_absolute_home_14264`.
fn root_under(home: Option<PathBuf>) -> Option<PathBuf> {
    home.filter(|home| home.is_absolute())
        .map(|home| crate::core::config_base::framework_root_under(&home))
}

/// [`argv`] with the launch sidecars read under `root` (`None`: none read).
///
/// Test: `a_send_to_a_recorded_architect_session_leaves_copy_mode_first_14264`.
fn argv_at(cmd: &TmuxCommand, root: Option<&Path>) -> Vec<String> {
    let send = tmux_argv(cmd);
    let TmuxCommand::SendKeys { target, .. } = cmd else {
        return send;
    };
    if !is_architect_session(&target.session, root) {
        return send;
    }
    let to = target.as_target();
    let mut argv: Vec<String> = ["copy-mode", "-q", "-t", &to, ";"]
        .map(str::to_owned)
        .to_vec();
    // tmux drops an argument's last `;` (it ends the command); `\;` types it.
    argv.extend(send.into_iter().map(|a| match a.strip_suffix(';') {
        Some(text) => format!("{text}\\;"),
        None => a,
    }));
    argv
}

/// Whether tmux session `session` is the Architect's.
///
/// What: `true` for [`DEFAULT_ARCHITECT_SESSION`] and for a name a sidecar
/// under `root` records. When the sidecars do not read, `true` for every
/// session (fail closed, logged): `copy-mode -q` leaves a pane that is in no
/// mode as it is, and `\;` types the `;` tmux would drop, so the send stays
/// whole, while a plain send to a scrolled-up renamed Architect is lost.
fn is_architect_session(session: &str, root: Option<&Path>) -> bool {
    // #14264: the Architect is who the launch record names, not one fixed name.
    if session == DEFAULT_ARCHITECT_SESSION {
        return true;
    }
    let Some(root) = root else {
        return false;
    };
    match recorded_session_names(root) {
        Ok(names) => names.iter().any(|name| name == session),
        Err(why) => {
            // #14264: fail closed; an unreadable sidecar may name this session.
            tracing::warn!(%why, "#14264: Architect launch sidecars unreadable; copy-mode send");
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::architect_session::record_launch;
    use crate::core::tmux::TmuxTarget;

    fn enter(target: TmuxTarget) -> TmuxCommand {
        TmuxCommand::SendKeys {
            target,
            keys: "Enter".to_owned(),
            literal: false,
        }
    }

    #[test]
    fn only_a_send_to_the_architect_leaves_copy_mode_first() {
        assert_eq!(
            argv(&enter(TmuxTarget::pane("tm-architect", "%3"))).join(" "),
            "copy-mode -q -t %3 ; send-keys -t %3 Enter"
        );
        assert_eq!(
            argv(&enter(TmuxTarget::session("tm-architect"))).join(" "),
            "copy-mode -q -t =tm-architect: ; send-keys -t =tm-architect: Enter"
        );
        // tmux ends the command at an argument's last ";" and types "\\;" as ";".
        for (text, arg) in [("stop;", "stop\\;"), ("a\\;", "a\\\\;"), (";;", ";\\;")] {
            let typed = argv(&TmuxCommand::SendKeys {
                target: TmuxTarget::pane("tm-architect", "%3"),
                keys: text.to_owned(),
                literal: true,
            });
            assert_eq!(typed.last().map(String::as_str), Some(arg));
        }
        let other = enter(TmuxTarget::pane("tm-architect-poll", "%4"));
        assert_eq!(argv(&other), tmux_argv(&other));
    }

    /// 🔴 REGRESSION (#14264 AC1): an Architect that `tm fleet init
    /// --session` started under another name got a plain `send-keys`.
    #[test]
    fn a_send_to_a_recorded_architect_session_leaves_copy_mode_first_14264() {
        let dir = tempfile::tempdir().expect("scratch");
        let root = dir.path().join(".trusty-mpm");
        let project = dir.path().join("project");
        std::fs::create_dir(&project).expect("project dir");
        let project = std::fs::canonicalize(&project).expect("canonical project");
        let ops = enter(TmuxTarget::pane("tm-supervisor", "%7"));
        // Before the launch record names it, `tm-supervisor` is any session.
        assert_eq!(argv_at(&ops, Some(&root)), tmux_argv(&ops));
        record_launch(&root, std::process::id(), &project, "tm-supervisor").expect("record");
        assert_eq!(
            argv_at(&ops, Some(&root)).join(" "),
            "copy-mode -q -t %7 ; send-keys -t %7 Enter"
        );
        // Its poller, and a session no record names, keep their argv.
        for other in ["tm-supervisor-poll", "tm-api"] {
            let send = enter(TmuxTarget::pane(other, "%8"));
            assert_eq!(argv_at(&send, Some(&root)), tmux_argv(&send), "{other}");
        }
    }

    /// 🔴 REGRESSION (#14264 review, Fail-Open): one sidecar that does not
    /// parse turned copy-mode handling off for every renamed Architect.
    #[test]
    fn an_unreadable_sidecar_keeps_copy_mode_handling_14264() {
        let dir = tempfile::tempdir().expect("scratch");
        let root = dir.path().join(".trusty-mpm");
        let launch = root.join(crate::core::architect_launch::ARCHITECT_DIR);
        std::fs::create_dir_all(&launch).expect("launch dir");
        std::fs::write(launch.join("1.architect-session"), "not json").expect("sidecar");
        assert!(
            recorded_session_names(&root).is_err(),
            "the sidecar must not read"
        );
        for session in ["tm-supervisor", "tm-api"] {
            let send = enter(TmuxTarget::pane(session, "%9"));
            assert_eq!(
                argv_at(&send, Some(&root)).join(" "),
                "copy-mode -q -t %9 ; send-keys -t %9 Enter",
                "{session}"
            );
        }
    }

    /// The production root is the framework root of an absolute home only.
    #[test]
    fn the_host_root_is_the_framework_root_of_an_absolute_home_14264() {
        let home = PathBuf::from("/Users/someone");
        assert_eq!(
            root_under(Some(home.clone())),
            Some(crate::core::config_base::framework_root_under(&home))
        );
        assert_eq!(root_under(Some(PathBuf::from("relative/home"))), None);
        assert_eq!(root_under(None), None);
    }
}
