//! Finding a running `relay.sh` or Python poller, and waiting for its end.
//!
//! Why: a cutover must not cut off a cue the Python poller is typing, and must
//! know that the poller has ended before it judges the poller's send records
//! (#12301). The quiet time makes a cut-off cue rare; what makes a second send
//! impossible is `tasks::track::unrecorded`.
//! What: [`running_relays`] lists the pids of every `bash <dir>/relay.sh`
//! from `ps`; [`relay_pids`] is its reading. A relay of any checkout counts:
//! a false match only delays the cutover. A listing that fails, has a line
//! without a pid, or does not show this process is an error, never "none".
//! [`wait_for_none`] asks [`Ops::running_relays`] until no relay runs;
//! [`wait_for_poller_exit`] waits for the stopped poller.
//! Test: `relay_pids_finds_the_scripts_argv_only`,
//! `relay_pids_refuses_a_listing_it_cannot_trust`,
//! `is_poller_matches_this_checkout_only`, `tests/sched_cutover_relay.rs`.

use std::path::Path;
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

/// The `<dir>/` of `<program> <dir>/<script> ...` when `program` fits, however
/// it is named; empty when the script is named without a directory.
fn script_dir<'a>(command: &'a str, script: &str, program: fn(&str) -> bool) -> Option<&'a str> {
    let (exe, rest) = command.split_once(' ')?;
    if !program(exe.rsplit('/').next()?) || rest.starts_with('-') {
        return None;
    }
    // `ps` joins the arguments with spaces and a directory may hold one, so
    // the script's path is read up to the name, not up to the first space.
    let (dir, after) = rest.split_once(script)?;
    ((dir.is_empty() || dir.ends_with('/')) && (after.is_empty() || after.starts_with(' ')))
        .then_some(dir)
}

fn is_shell(name: &str) -> bool {
    matches!(name, "bash" | "sh")
}

/// True for `bash <dir>/relay.sh ...`, however `bash` is named.
fn is_relay(command: &str) -> bool {
    script_dir(command, "relay.sh", is_shell).is_some()
}

/// True for the Python poller or its supervisor out of `scripts` (resolved).
/// A relative script path cannot be resolved here and counts as ours.
fn is_poller(command: &str, scripts: &Path) -> bool {
    // macOS names the framework interpreter `Python`.
    let python = |name: &str| name.to_ascii_lowercase().starts_with("python");
    let dir = script_dir(command, "fleet-poll.py", python)
        .or_else(|| script_dir(command, "poll-supervise.sh", is_shell));
    dir.map(Path::new)
        .is_some_and(|d| d.is_relative() || d.canonicalize().is_ok_and(|real| real == scripts))
}

/// The pids in `listing`, the output of `ps -o pid= -o command=`, whose
/// command is `wanted`.
fn pids(listing: &str, own: u32, wanted: impl Fn(&str) -> bool) -> Result<Vec<u32>, String> {
    let (mut out, mut complete) = (Vec::new(), false);
    for line in listing.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let (pid, command) = line.split_once(' ').unwrap_or((line, ""));
        let pid: u32 = pid.parse().map_err(|_| "a ps line has no pid".to_owned())?;
        complete |= pid == own;
        if wanted(command.trim_start()) {
            out.push(pid);
        }
    }
    if complete {
        Ok(out)
    } else {
        Err("the ps listing does not show this process".to_owned())
    }
}

/// The relays in `listing`, the output of `ps -o pid= -o command=`.
///
/// # Errors
/// A line without a pid, or no line for `own`: the listing is not complete.
pub fn relay_pids(listing: &str, own: u32) -> Result<Vec<u32>, String> {
    pids(listing, own, is_relay)
}

/// Every process of this host as `ps -o pid= -o command=` prints it.
fn listing() -> Result<String, String> {
    let mut cmd = Command::new("ps");
    cmd.args(["-axww", "-o", "pid=", "-o", "command="]);
    let done = run_bounded(cmd, PS_TIMEOUT).map_err(|e| match e {
        RunFailure::Timeout => "ps timed out".to_owned(),
        RunFailure::Spawn(e) | RunFailure::Wait(e) => format!("ps: {e}"),
    })?;
    if !done.status.success() {
        return Err(format!("ps failed: {}", done.status));
    }
    Ok(String::from_utf8_lossy(&done.stdout).into_owned())
}

/// The pids of the relays running on this host.
///
/// # Errors
/// `ps` cannot be run, fails or hangs, or [`relay_pids`] refuses its output.
pub fn running_relays() -> Result<Vec<u32>, String> {
    relay_pids(&listing()?, std::process::id())
}

/// Why: `tmux kill-session` returns before the poller is gone, and the send
/// records may be judged only once it can type nothing more (#12301).
/// What: waits until no `fleet-poll.py` or `poll-supervise.sh` of
/// `<root>/scripts` runs. The poller the Architect runs takes no
/// `inbox/poll.lock`, so the process list is the only proof.
/// Test: `poller_wait_ends_with_the_poller`, `is_poller_matches_this_checkout_only`.
///
/// # Errors
/// One still runs after `bound`, or the process list cannot be read.
pub fn wait_for_poller_exit(root: &Path, bound: Duration) -> Result<(), String> {
    let scripts = root.join("scripts");
    let scripts = scripts.canonicalize().unwrap_or(scripts);
    let start = Instant::now();
    loop {
        let left = pids(&listing()?, std::process::id(), |c| is_poller(c, &scripts))
            .map_err(|e| format!("cannot tell whether the Python poller has ended ({e})"))?;
        if left.is_empty() {
            return Ok(());
        }
        if start.elapsed() >= bound {
            return Err(format!(
                "the Python poller still runs (pid {})",
                joined(&left)
            ));
        }
        std::thread::sleep(RETRY);
    }
}

fn joined(pids: &[u32]) -> String {
    let all: Vec<String> = pids.iter().map(u32::to_string).collect();
    all.join(", ")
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
                joined(&pids)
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

    #[test]
    fn is_poller_matches_this_checkout_only() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().canonicalize().expect("root");
        for d in ["mine/scripts", "other/scripts"] {
            std::fs::create_dir_all(root.join(d)).expect("dir");
        }
        let (mine, other) = (root.join("mine/scripts"), root.join("other/scripts"));
        let (m, o) = (mine.display(), other.display());
        for (command, want) in [
            (format!("python3 {m}/fleet-poll.py --interval 60"), true),
            (format!("/a/MacOS/Python {m}/fleet-poll.py"), true),
            (format!("bash {m}/poll-supervise.sh"), true),
            (format!("python3 {m}/../scripts/fleet-poll.py"), true),
            ("python3 scripts/fleet-poll.py --once".to_owned(), true),
            (format!("python3 {o}/fleet-poll.py"), false),
            ("python3 /gone/scripts/fleet-poll.py".to_owned(), false),
            (format!("python3 {m}/fleet-poll-ledger.py"), false),
            (format!("vim {m}/fleet-poll.py"), false),
        ] {
            assert_eq!(is_poller(&command, &mine), want, "{command}");
        }
    }

    /// An empty, cut or garbled listing is "cannot tell", never "none".
    #[test]
    fn relay_pids_refuses_a_listing_it_cannot_trust() {
        for bad in ["", "1 /sbin/launchd\n", "99 own\nno pid here\n"] {
            assert!(relay_pids(bad, 99).is_err(), "{bad:?}");
        }
    }
}
