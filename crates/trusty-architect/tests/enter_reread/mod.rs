//! #14264: the calls a golden wants, plus the box read after each Enter.
//!
//! Why: the port's `send_cmd` reads the box again after it submits a `/`
//! command; the frozen scripts behind the goldens do not. The goldens stay as
//! recorded, and the one added read is still pinned in place.
//! What: [`with_reread`] repeats the echo poll's sleep and box capture after
//! the Enter that submits a `/` command. An Enter that no box capture
//! precedes (`/exit`) or that submits other text is left alone.
//! Test: `every_golden_case_replays_against_the_port`,
//! `relaunch_goldens_replay`, `fleet_goldens_replay`.

/// `calls` with the read after each submitted `/` command.
pub fn with_reread(calls: &[Vec<String>]) -> Vec<Vec<String>> {
    let has = |call: &[String], arg: &str| call.iter().any(|a| a == arg);
    let mut out = Vec::new();
    let mut typed = false;
    for (i, call) in calls.iter().enumerate() {
        out.push(call.clone());
        if has(call, "-l") {
            typed = call.last().is_some_and(|a| a.starts_with('/'));
        }
        if typed && has(call, "Enter") && has(&calls[i - 1], "-e") {
            out.extend_from_slice(&calls[i - 2..i]);
            typed = false;
        }
    }
    out
}
