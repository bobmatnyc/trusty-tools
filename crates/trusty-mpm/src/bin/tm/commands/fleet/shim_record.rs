//! The launch shim's failed Architect record write, relayed to the caller
//! that typed the shim's line (#12308).
//!
//! Why: when its record write fails the shim stops the `claude` it spawned at
//! once, so the caller's pane probe finds no `claude` and took its "no
//! `claude` appeared" arm: `tm fleet init` warned and exited 0. The shim notes
//! the failure in its tmux session's environment table before the stop; the
//! caller reads the note after its own bind and fails as for a record it could
//! not write itself.
//! What: [`KEY`] holds `<pid> <why>`. The shim runs [`set_argv`]; the caller
//! runs [`clear_argv`] before it types the line and [`overlay`] after its bind.
//! Test: `a_shim_note_turns_any_binding_into_shim_stopped_12308`,
//! `an_unreadable_note_keeps_the_binding_12308`,
//! `fleet_init_fails_and_stops_the_architect_when_its_record_cannot_be_written`.

use std::process::Output;

use trusty_mpm::core::tmux::exact_session_target;
use trusty_mpm::core::twin_identity::ArmingRecord;

use super::launch::Unbound;

/// The session-environment variable the shim's failure note lives in.
pub(crate) const KEY: &str = "TM_ARCHITECT_RECORD_FAILED";

/// tmux argv that notes on `session` that the record for `pid` failed (`why`).
pub(crate) fn set_argv(session: &str, pid: u32, why: &str) -> Vec<String> {
    let value = format!("{pid} {why}");
    [
        "set-environment",
        "-t",
        &exact_session_target(session),
        KEY,
        &value,
    ]
    .map(str::to_owned)
    .to_vec()
}

/// tmux argv that drops an earlier launch's note from `session`.
pub(crate) fn clear_argv(session: &str) -> Vec<String> {
    [
        "set-environment",
        "-u",
        "-t",
        &exact_session_target(session),
        KEY,
    ]
    .map(str::to_owned)
    .to_vec()
}

/// `binding`, overridden by the shim's note on `session` when there is one.
///
/// What: reads [`KEY`] through `run`. A note is [`Unbound::ShimStopped`],
/// whatever `binding` says, since the shim stopped the `claude`. No note keeps
/// `binding`. A read that fails keeps `binding`, and a `NoClaude` reason says
/// the note could not be read.
pub(crate) fn overlay(
    binding: Result<ArmingRecord, Unbound>,
    session: &str,
    run: impl FnOnce(&[String]) -> std::io::Result<Output>,
) -> Result<ArmingRecord, Unbound> {
    let argv = trusty_mpm::core::tmux::show_environment_argv(Some(session), KEY);
    let note = run(&argv)
        .map_err(|e| e.to_string())
        .and_then(|out| read(&out));
    match (note, binding) {
        (Ok(Some((pid, why))), _) => Err(Unbound::ShimStopped { pid, why }),
        (Ok(None), binding) | (Err(_), binding @ (Ok(_) | Err(Unbound::NotRecorded(_)))) => binding,
        (Err(_), binding @ Err(Unbound::ShimStopped { .. })) => binding,
        (Err(err), Err(Unbound::NoClaude(why))) => Err(Unbound::NoClaude(format!(
            "{why}; the launch shim's record note could not be read: {err}"
        ))),
    }
}

/// The `(pid, why)` note in a `show-environment` reply; `None` when unset.
fn read(out: &Output) -> Result<Option<(u32, String)>, String> {
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return if stderr.contains("unknown variable") {
            Ok(None)
        } else {
            Err(format!("tmux show-environment {KEY}: {}", stderr.trim()))
        };
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let value = stdout
        .trim_end_matches('\n')
        .strip_prefix(&format!("{KEY}="))
        .ok_or_else(|| format!("tmux show-environment {KEY} answered {:?}", stdout.trim()))?;
    let (pid, why) = value
        .split_once(' ')
        .and_then(|(pid, why)| Some((pid.parse().ok()?, why.to_owned())))
        .ok_or_else(|| format!("{KEY} holds no `<pid> <why>`: {value:?}"))?;
    Ok(Some((pid, why)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt as _;

    fn reply(code: i32, stdout: &str, stderr: &str) -> std::io::Result<Output> {
        Ok(Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        })
    }

    fn record() -> ArmingRecord {
        ArmingRecord {
            pid: 7,
            start_time: 1,
            project_dir: "/p".into(),
            armed_at: String::new(),
        }
    }

    /// #12308: a note fails any binding as `ShimStopped`, with the shim's pid
    /// and reason; no note keeps the binding.
    #[test]
    fn a_shim_note_turns_any_binding_into_shim_stopped_12308() {
        let note = format!("{KEY}=42 cannot write /r/42.architect: denied (os error 13)\n");
        let stopped = Unbound::ShimStopped {
            pid: 42,
            why: "cannot write /r/42.architect: denied (os error 13)".to_owned(),
        };
        for binding in [Ok(record()), Err(Unbound::NoClaude("none".to_owned()))] {
            let got = overlay(binding, "tm-architect", |argv| {
                assert_eq!(argv.last().map(String::as_str), Some(KEY));
                reply(0, &note, "")
            });
            assert_eq!(got, Err(stopped.clone()));
        }
        let unset = |_: &[String]| reply(1, "", &format!("unknown variable: {KEY}\n"));
        assert_eq!(overlay(Ok(record()), "s", unset), Ok(record()));
    }

    /// #12308 Fail-Open Check: a note that cannot be read never turns an
    /// unbound launch into a bound one, and says so on a `NoClaude`.
    #[test]
    fn an_unreadable_note_keeps_the_binding_12308() {
        let broken = |_: &[String]| reply(1, "", "no server running\n");
        let got = overlay(Err(Unbound::NoClaude("none".to_owned())), "s", broken);
        assert!(
            matches!(&got, Err(Unbound::NoClaude(why)) if why.contains("no server running")),
            "{got:?}"
        );
        let garbled = |_: &[String]| reply(0, &format!("{KEY}=x\n"), "");
        let not = Err(Unbound::NotRecorded("denied".to_owned()));
        assert_eq!(overlay(not.clone(), "s", garbled), not);
    }
}
