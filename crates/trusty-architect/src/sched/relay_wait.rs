//! Finding a running `relay.sh`, and waiting until none runs.
//!
//! Why: the Python poller saves its send record only after its factory pass.
//! A cutover that stops it inside a send loses that record, and the Rust
//! sender could type the same cue again (#12301).
//! What: [`running_relays`] lists the pids of every `bash <dir>/relay.sh`
//! from `ps`; [`relay_pids`] is its reading. A relay of any checkout counts:
//! a false match only delays the cutover. A listing that fails, has a line
//! without a pid, or does not show this process is an error, never "none".
//! [`wait_for_none`] asks [`Ops::running_relays`] until no relay runs.
//! Test: `relay_pids_finds_the_scripts_argv_only`,
//! `relay_pids_refuses_a_listing_it_cannot_trust`, `tests/sched_cutover_relay.rs`.

use std::process::Command;
use std::time::{Duration, Instant};

use super::cutover::Ops;
use crate::process::{RunFailure, run_bounded};

/// How long a cutover waits for running relays: the Python poller gives one
/// relay 60 s and may start several in one pass.
pub const RELAY_WAIT: Duration = Duration::from_secs(150);
/// How long no relay must be seen before the Python poller is stopped: it
/// probes the next pane, or saves its record, between and after its relays.
pub const RELAY_QUIET: Duration = Duration::from_secs(2);
const RETRY: Duration = Duration::from_millis(250);
const PS_TIMEOUT: Duration = Duration::from_secs(20);

/// True for `bash <dir>/relay.sh ...`, however `bash` is named.
fn is_relay(command: &str) -> bool {
    const SCRIPT: &str = "relay.sh";
    let Some((program, rest)) = command.split_once(' ') else {
        return false;
    };
    if !matches!(program.rsplit('/').next(), Some("bash" | "sh")) || rest.starts_with('-') {
        return false;
    }
    // `ps` joins the arguments with spaces and a directory may hold one, so
    // the script's path is read up to the name, not up to the first space.
    rest.match_indices(SCRIPT).next().is_some_and(|(i, _)| {
        let (dir, after) = (&rest[..i], &rest[i + SCRIPT.len()..]);
        (dir.is_empty() || dir.ends_with('/')) && (after.is_empty() || after.starts_with(' '))
    })
}

/// The relays in `listing`, the output of `ps -o pid= -o command=`.
///
/// # Errors
/// A line without a pid, or no line for `own`: the listing is not complete.
pub fn relay_pids(listing: &str, own: u32) -> Result<Vec<u32>, String> {
    let (mut out, mut complete) = (Vec::new(), false);
    for line in listing.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let (pid, command) = line.split_once(' ').unwrap_or((line, ""));
        let pid: u32 = pid.parse().map_err(|_| "a ps line has no pid".to_owned())?;
        complete |= pid == own;
        if is_relay(command.trim_start()) {
            out.push(pid);
        }
    }
    if complete {
        Ok(out)
    } else {
        Err("the ps listing does not show this process".to_owned())
    }
}

/// The pids of the relays running on this host.
///
/// # Errors
/// `ps` cannot be run, fails or hangs, or [`relay_pids`] refuses its output.
pub fn running_relays() -> Result<Vec<u32>, String> {
    let mut cmd = Command::new("ps");
    cmd.args(["-axww", "-o", "pid=", "-o", "command="]);
    let done = run_bounded(cmd, PS_TIMEOUT).map_err(|e| match e {
        RunFailure::Timeout => "ps timed out".to_owned(),
        RunFailure::Spawn(e) | RunFailure::Wait(e) => format!("ps: {e}"),
    })?;
    if !done.status.success() {
        return Err(format!("ps failed: {}", done.status));
    }
    relay_pids(&String::from_utf8_lossy(&done.stdout), std::process::id())
}

/// Waits until `ops` has seen no relay for `quiet`.
///
/// Postcondition: returns within `bound` plus `quiet` (plus one reading).
///
/// # Errors
/// A relay is seen when `bound` has passed, or the relays cannot be read.
pub(super) fn wait_for_none(ops: &dyn Ops, bound: Duration, quiet: Duration) -> Result<(), String> {
    let start = Instant::now();
    let mut clear: Option<Instant> = None;
    loop {
        let pids = ops
            .running_relays()
            .map_err(|e| format!("cannot tell whether a Python relay runs ({e})"))?;
        if pids.is_empty() {
            if clear.get_or_insert_with(Instant::now).elapsed() >= quiet {
                return Ok(());
            }
        } else if start.elapsed() >= bound {
            return Err(format!(
                "a Python relay still runs after {} s (pid {})",
                bound.as_secs(),
                pids.iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        } else {
            clear = None;
        }
        std::thread::sleep(RETRY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_pids_finds_the_scripts_argv_only() {
        let listing = "    1 /sbin/launchd\n\
             \x20  20 bash /a/scripts/relay.sh pm-beta [Owner Architect 08:00Z] text\n\
             \x20  21 /bin/bash /a dir/scripts/relay.sh --no-task pm-beta text\n\
             \x20  22 bash scripts/relay.sh pm-beta text\n\
             \x20  23 bash relay.sh\n\
             \x20  30 vim /a/scripts/relay.sh\n\
             \x20  31 bash -c grep x /a/scripts/relay.sh\n\
             \x20  32 bash /a/scripts/my-relay.sh pm-beta\n\
             \x20  33 bash /a/scripts/relay.sh.bak pm-beta\n\
             \x20  34 (bash)\n\
             \x20  99 own\n";
        assert_eq!(relay_pids(listing, 99), Ok(vec![20, 21, 22, 23]));
    }

    /// An empty, cut or garbled listing is "cannot tell", never "none".
    #[test]
    fn relay_pids_refuses_a_listing_it_cannot_trust() {
        for bad in ["", "1 /sbin/launchd\n", "99 own\nno pid here\n"] {
            assert!(relay_pids(bad, 99).is_err(), "{bad:?}");
        }
    }
}
