//! Notices a command prints once, before it starts its own work.
//!
//! Why: a state that limits tm, such as an unsupported project layout, is told
//! to the user at the command they typed. Hooks, the status line and the other
//! commands a program runs stay silent.
//! What: [`print_for`], called once from `main` after parsing. It writes to
//! stderr only and never stops the command.
//! Test: `only_commands_a_user_types_print_a_notice`.

use crate::cli::Command;
use trusty_mpm::core::{git_version, old_layout};

/// Is `command` one a user types to work with a project or its worktrees?
///
/// Test: `only_commands_a_user_types_print_a_notice`.
fn wants_notice(command: &Option<Command>) -> bool {
    matches!(
        command,
        None | Some(
            Command::Doctor { .. }
                | Command::Launch { .. }
                | Command::Session { .. }
                | Command::Sessions { .. }
                | Command::Status
                | Command::Worktrees(_)
        )
    )
}

/// Print the notices that apply to `command` in the current directory.
///
/// Test: `only_commands_a_user_types_print_a_notice`; the texts are
/// `the_notice_is_short_and_says_where_the_steps_are` and
/// `the_steps_are_complete_and_delete_nothing`.
pub(crate) fn print_for(command: &Option<Command>) {
    if !wants_notice(command) {
        return;
    }
    if let Some(text) = git_version::notice() {
        eprintln!("{text}\n");
    }
    if let Ok(cwd) = std::env::current_dir()
        && let Some(project) = old_layout::project_above(&cwd)
    {
        eprintln!("{}\n", old_layout::notice(project));
        // The steps are too long for every start; `tm doctor` prints them.
        if matches!(command, Some(Command::Doctor { .. })) {
            eprintln!("{}\n", old_layout::convert_steps(project));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn only_commands_a_user_types_print_a_notice() {
        for (argv, want) in [
            (vec!["tm"], true),
            (vec!["tm", "doctor"], true),
            (vec!["tm", "status"], true),
            (vec!["tm", "worktrees"], true),
            (vec!["tm", "sessions", "start"], true),
            (vec!["tm", "daemon"], false),
            (vec!["tm", "serve", "--stdio"], false),
            (vec!["tm", "whats-new"], false),
        ] {
            let cli = crate::cli::Cli::try_parse_from(&argv)
                .unwrap_or_else(|e| panic!("argv {argv:?} must parse: {e}"));
            assert_eq!(wants_notice(&cli.command), want, "{argv:?}");
        }
    }
}
