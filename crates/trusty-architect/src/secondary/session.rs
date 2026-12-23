//! `current_session()`: the session name from the tm environment (#12286).
//!
//! Why: the PM-side rules must not trust tool input for the session name
//! (SPEC SU-3); the script reads it from the environment, else from tmux.
//! What: [`current`] is `SECONDARY_GUARD_SESSION`, else `TM_SESSION_NAME`,
//! else `tmux display-message -p -t $TMUX_PANE '#{session_name}'` (2 s
//! bound), else `""`.
//! Departure (#12286): a `TMUX_PANE` that is not a `%N` pane id reads as
//! `""` (the PM rules apply) where the script passed it to tmux as given.
//! Test: the `pm-*` goldens (`SECONDARY_GUARD_SESSION`).

use std::time::Duration;

use super::cli::Options;
use crate::{PaneId, SystemTmux, Tmux};

/// `current_session()`.
pub(crate) fn current(opts: &Options) -> String {
    if let Some(name) = opts
        .env("SECONDARY_GUARD_SESSION")
        .or_else(|| opts.env("TM_SESSION_NAME"))
    {
        return name.to_owned();
    }
    let Some(pane) = opts.env("TMUX_PANE").and_then(|p| PaneId::parse(p).ok()) else {
        return String::new();
    };
    let tmux = SystemTmux::new().with_timeout(Duration::from_secs(2));
    tmux.run(&[
        "display-message",
        "-p",
        "-t",
        pane.as_target(),
        "#{session_name}",
    ])
    .map(|out| crate::pystr::strip(&out).to_owned())
    .unwrap_or_default()
}
