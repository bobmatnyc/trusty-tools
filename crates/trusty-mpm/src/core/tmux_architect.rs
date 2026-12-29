//! tm's own sends into the Architect's session leave copy mode first (#14264).
//!
//! Why: `session_send` can type into `tm-architect`. In a pane that is
//! scrolled up (copy mode) `send-keys` runs the text as copy-mode commands:
//! it opens tmux prompts and the message is lost. The scope is the Architect
//! only; tm's sends to other sessions keep their argv.
//! What: [`argv`] is [`tmux_argv`] with `copy-mode -q -t T ;` in front of a
//! `send-keys` to [`DEFAULT_ARCHITECT_SESSION`], in one tmux call. A
//! text that ends in `;` gets `\;`, or tmux would drop it. An
//! Architect with another recorded session name is not covered.
//! Test: `only_a_send_to_the_architect_leaves_copy_mode_first`.

use crate::core::architect_session::DEFAULT_ARCHITECT_SESSION;
use crate::core::tmux::{TmuxCommand, tmux_argv};

/// The argv tm spawns for `cmd`; see the module doc.
pub(crate) fn argv(cmd: &TmuxCommand) -> Vec<String> {
    let send = tmux_argv(cmd);
    match cmd {
        TmuxCommand::SendKeys { target, .. } if target.session == DEFAULT_ARCHITECT_SESSION => {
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
        _ => send,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::tmux::TmuxTarget;

    #[test]
    fn only_a_send_to_the_architect_leaves_copy_mode_first() {
        let send = |target: TmuxTarget| TmuxCommand::SendKeys {
            target,
            keys: "Enter".to_owned(),
            literal: false,
        };
        assert_eq!(
            argv(&send(TmuxTarget::pane("tm-architect", "%3"))).join(" "),
            "copy-mode -q -t %3 ; send-keys -t %3 Enter"
        );
        assert_eq!(
            argv(&send(TmuxTarget::session("tm-architect"))).join(" "),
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
        let other = send(TmuxTarget::pane("tm-architect-poll", "%4"));
        assert_eq!(argv(&other), tmux_argv(&other));
    }
}
