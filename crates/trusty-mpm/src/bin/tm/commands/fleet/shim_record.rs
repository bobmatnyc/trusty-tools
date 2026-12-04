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
//! #12378: with no `claude` found, an unreadable note fails `init`, and so
//! does an unset one unless a live process holds the shim's launch record for
//! the session ([`shim_recorded`]): a shim whose note write failed left none.
//! Test: `a_shim_note_turns_any_binding_into_shim_stopped_12308`,
//! `an_unreadable_note_keeps_the_binding_12308`,
//! `an_unread_note_with_no_claude_fails_init_12378`,
//! `no_note_and_no_shim_record_fails_init_12378`,
//! `a_live_shim_record_finds_only_its_own_session_12378`,
//! `fleet_init_fails_and_stops_the_architect_when_its_record_cannot_be_written`,
//! `fleet_init_fails_when_no_claude_appears_and_the_shim_note_cannot_be_read_12378`.

use std::path::Path;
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
/// any other `binding`; on a `NoClaude` it asks `recorded` ([`shim_recorded`])
/// and keeps the `NoClaude` warning only on `Ok(true)`, else it is
/// [`Unbound::NoShimRecord`] (#12378). A read that fails keeps any other
/// `binding`, and turns a `NoClaude` into [`Unbound::NoteUnread`] (#12378).
/// Test: `a_shim_note_turns_any_binding_into_shim_stopped_12308`,
/// `an_unreadable_note_keeps_the_binding_12308`,
/// `an_unread_note_with_no_claude_fails_init_12378`,
/// `no_note_and_no_shim_record_fails_init_12378`.
pub(crate) fn overlay(
    binding: Result<ArmingRecord, Unbound>,
    session: &str,
    run: impl FnOnce(&[String]) -> std::io::Result<Output>,
    recorded: impl FnOnce() -> Result<bool, String>,
) -> Result<ArmingRecord, Unbound> {
    let argv = trusty_mpm::core::tmux::show_environment_argv(Some(session), KEY);
    let note = run(&argv)
        .map_err(|e| e.to_string())
        .and_then(|out| read(&out));
    match (note, binding) {
        (Ok(Some((pid, why))), _) => Err(Unbound::ShimStopped { pid, why }),
        // #12378: no note; only the shim's own live launch record keeps the
        // #8436 warning, since a shim whose note write failed left none.
        (Ok(None), Err(Unbound::NoClaude(why))) => match recorded() {
            Ok(true) => Err(Unbound::NoClaude(why)),
            Ok(false) => Err(Unbound::NoShimRecord(format!(
                "{why}, and no live process holds the launch shim's record for {session}"
            ))),
            Err(err) => Err(Unbound::NoShimRecord(format!(
                "{why}; the launch shim's record for {session} could not be read: {err}"
            ))),
        },
        (Ok(None), binding) | (Err(_), binding @ (Ok(_) | Err(Unbound::NotRecorded(_)))) => binding,
        (
            Err(_),
            binding @ Err(
                Unbound::ShimStopped { .. } | Unbound::NoteUnread(_) | Unbound::NoShimRecord(_),
            ),
        ) => binding,
        // #12378: fail closed; the unread note may say the shim stopped it.
        (Err(err), Err(Unbound::NoClaude(why))) => Err(Unbound::NoteUnread(format!(
            "{why}; the launch shim's record note could not be read: {err}"
        ))),
    }
}

/// Whether a live process holds the shim's launch record for `session`.
///
/// Why: #12378 — a shim that cannot write its note leaves the caller an unset
/// one, as for a `claude` the pane probe cannot name (#8436). The shim records
/// at spawn (#12308), so only a launch whose shim recorded normally leaves a
/// record whose process still runs.
/// What: each `*.architect-session` sidecar under `root/architect-launch`
/// naming `session` whose pid passes [`check_session_binding`] for
/// `project_dir` (live process, record, start time, session name). No
/// directory is `Ok(false)`; an unreadable directory is `Err`. A sidecar gone
/// when read is skipped; one that cannot be read or parsed does not stop the
/// scan, and makes it `Err` only when no record matches (it may be ours).
/// Test: `a_live_shim_record_finds_only_its_own_session_12378`,
/// `a_corrupt_other_sidecar_keeps_a_live_record_12378`,
/// `a_vanished_sidecar_is_skipped_12378`,
/// `no_match_and_an_unreadable_sidecar_stays_err_12378`.
///
/// [`check_session_binding`]: trusty_mpm::core::architect_session::check_session_binding
pub(crate) fn shim_recorded(
    root: &Path,
    project_dir: &Path,
    session: &str,
) -> Result<bool, String> {
    use trusty_mpm::core::architect_session::{SESSION_EXT, check_session_binding, read_sidecar};
    let dir = root.join(trusty_mpm::core::architect_launch::ARCHITECT_DIR);
    let entries = match std::fs::read_dir(&dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("{}: {e}", dir.display())),
        Ok(entries) => entries,
    };
    // #12378: one bad or pruned sidecar (another session's, or one
    // `prune_replaced` removed mid-scan) must not fail a live record; keep
    // the first failure and fail closed only if nothing matches.
    let mut unread = None;
    for entry in entries {
        let path = match entry {
            Ok(entry) => entry.path(),
            Err(e) => {
                unread.get_or_insert_with(|| format!("{}: {e}", dir.display()));
                continue;
            }
        };
        if path.extension().and_then(|e| e.to_str()) != Some(SESSION_EXT) {
            continue;
        }
        let (pid, _, named) = match read_sidecar(&path) {
            Ok(sidecar) => sidecar,
            Err(_) if matches!(path.try_exists(), Ok(false)) => continue,
            Err(e) => {
                unread.get_or_insert(e);
                continue;
            }
        };
        if named == session && check_session_binding(root, project_dir, session, pid).is_ok() {
            return Ok(true);
        }
    }
    unread.map_or(Ok(false), Err)
}

/// How often, and how far apart, [`wait_recorded`] asks for the shim's record.
const RECORD_WAIT: (u8, std::time::Duration) = (20, std::time::Duration::from_millis(500));

/// [`shim_recorded`], waited for as [`wait_recorded`] does.
///
/// Why: #12378 — a pane probe that cannot read tmux answers "no `claude`" at
/// once, before the typed line has started the shim, so one read found no
/// record and failed a launch whose shim recorded normally.
/// Test: `a_shim_record_written_after_the_first_read_counts_12378`.
pub(crate) fn await_shim_record(
    root: &Path,
    project_dir: &Path,
    session: &str,
) -> Result<bool, String> {
    wait_recorded(
        || shim_recorded(root, project_dir, session),
        std::thread::sleep,
    )
}

/// Ask `probe` until it answers `Ok(true)`, at most [`RECORD_WAIT`] times with
/// its delay between asks; the last answer is returned, so an `Err` or
/// `Ok(false)` on the last ask is the result.
///
/// Test: `the_record_wait_retries_until_a_found_record_12378`,
/// `a_corrupt_foreign_sidecar_waits_for_a_late_record_12378`.
fn wait_recorded(
    mut probe: impl FnMut() -> Result<bool, String>,
    mut sleep: impl FnMut(std::time::Duration),
) -> Result<bool, String> {
    let (attempts, delay) = RECORD_WAIT;
    for _ in 1..attempts {
        match probe() {
            // #12378: a scan `Err` (a corrupt foreign sidecar before our shim
            // recorded) is asked again too; the last answer still fails closed.
            Ok(false) | Err(_) => sleep(delay),
            Ok(true) => return Ok(true),
        }
    }
    probe()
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

    /// A `recorded` probe the overlay must not ask.
    fn unasked() -> Result<bool, String> {
        panic!("the shim record was read though a note answered")
    }

    /// No `claude`, and an unset note.
    fn none() -> Result<ArmingRecord, Unbound> {
        Err(Unbound::NoClaude("none".to_owned()))
    }

    fn unset(_: &[String]) -> std::io::Result<Output> {
        reply(1, "", &format!("unknown variable: {KEY}\n"))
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
            let got = overlay(
                binding,
                "tm-architect",
                |argv| {
                    assert_eq!(argv.last().map(String::as_str), Some(KEY));
                    reply(0, &note, "")
                },
                unasked,
            );
            assert_eq!(got, Err(stopped.clone()));
        }
        assert_eq!(overlay(Ok(record()), "s", unset, unasked), Ok(record()));
    }

    /// #12308 Fail-Open Check: a note that cannot be read never turns an
    /// unbound launch into a bound one.
    #[test]
    fn an_unreadable_note_keeps_the_binding_12308() {
        let garbled = |_: &[String]| reply(0, &format!("{KEY}=x\n"), "");
        let not = Err(Unbound::NotRecorded("denied".to_owned()));
        assert_eq!(overlay(not.clone(), "s", garbled, unasked), not);
    }

    /// #12378 Fail-Open Check: no `claude` and an unreadable note fails
    /// `init` (exit 1); it was a `NoClaude` warning and exit 0.
    #[test]
    fn an_unread_note_with_no_claude_fails_init_12378() {
        use super::super::launch::fails_init;
        let broken = |_: &[String]| reply(1, "", "no server running\n");
        let got = overlay(none(), "s", broken, unasked);
        assert!(
            fails_init(&got).is_some_and(|why| why.contains("no server running")),
            "an unread note left init exiting 0: {got:?}"
        );
    }

    /// #12378 Fail-Open Check: no `claude`, no note and no live shim record
    /// (the shim stopped its `claude` and could not note it) fails `init`.
    #[test]
    fn no_note_and_no_shim_record_fails_init_12378() {
        use super::super::launch::fails_init;
        let got = overlay(none(), "tm-a", unset, || Ok(false));
        assert!(
            fails_init(&got).is_some_and(|why| why.contains("no live process holds")),
            "no shim record left init exiting 0: {got:?}"
        );
    }

    /// #12378 Fail-Open Check: a shim record that cannot be read fails `init`.
    #[test]
    fn no_note_and_an_unreadable_shim_record_fails_init_12378() {
        use super::super::launch::fails_init;
        let got = overlay(none(), "tm-a", unset, || Err("denied".to_owned()));
        assert!(
            fails_init(&got).is_some_and(|why| why.contains("could not be read: denied")),
            "an unreadable shim record left init exiting 0: {got:?}"
        );
    }

    /// #12378: a shim that recorded its `claude` normally keeps the #8436
    /// `NoClaude` warning, which `init` does not fail on.
    #[test]
    fn no_note_and_a_live_shim_record_only_warns_12378() {
        use super::super::launch::fails_init;
        let got = overlay(none(), "tm-a", unset, || Ok(true));
        assert_eq!(got, none());
        assert_eq!(fails_init(&got), None);
    }

    /// #12378: [`shim_recorded`] counts only a record naming the session
    /// whose process runs; no directory, another session, another project or
    /// a stopped process is `false`, and a bad sidecar is `Err`.
    #[test]
    fn a_live_shim_record_finds_only_its_own_session_12378() {
        use trusty_mpm::core::architect_launch::ARCHITECT_DIR;
        let tmp = tempfile::tempdir().expect("tempdir");
        let (root, project) = (tmp.path().join("root"), tmp.path().join("arch"));
        std::fs::create_dir_all(&project).expect("project");
        assert_eq!(shim_recorded(&root, &project, "tm-a"), Ok(false));
        let me = std::process::id();
        trusty_mpm::core::architect_session::bind_architect(&root, me, &project, "tm-a")
            .expect("record");
        assert_eq!(shim_recorded(&root, &project, "tm-a"), Ok(true));
        assert_eq!(shim_recorded(&root, &project, "tm-b"), Ok(false));
        assert_eq!(shim_recorded(&root, tmp.path(), "tm-a"), Ok(false));
        // A stopped `claude`'s record: the same files under a reaped pid.
        let mut child = std::process::Command::new("true").spawn().expect("true");
        let dead = child.id();
        child.wait().expect("reap");
        let dir = root.join(ARCHITECT_DIR);
        for ext in ["architect", "architect-session"] {
            let raw = std::fs::read_to_string(dir.join(format!("{me}.{ext}"))).expect("read");
            let mut v: serde_json::Value = serde_json::from_str(&raw).expect("json");
            v["pid"] = dead.into();
            std::fs::write(dir.join(format!("{dead}.{ext}")), v.to_string()).expect("write");
            std::fs::remove_file(dir.join(format!("{me}.{ext}"))).expect("remove");
        }
        assert_eq!(shim_recorded(&root, &project, "tm-a"), Ok(false));
        std::fs::write(dir.join(format!("{dead}.architect-session")), "{}").expect("write");
        assert!(shim_recorded(&root, &project, "tm-a").is_err());
    }

    /// A temp root with `tm-a`'s live record bound for its project.
    fn bound_root() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (root, project) = (tmp.path().join("root"), tmp.path().join("arch"));
        std::fs::create_dir_all(&project).expect("project");
        trusty_mpm::core::architect_session::bind_architect(
            &root,
            std::process::id(),
            &project,
            "tm-a",
        )
        .expect("record");
        (tmp, root, project)
    }

    /// #12378: corrupt sidecars of other sessions never hide the live,
    /// matching record; the scan was `Err` on the first bad one it met.
    #[test]
    fn a_corrupt_other_sidecar_keeps_a_live_record_12378() {
        use trusty_mpm::core::architect_launch::ARCHITECT_DIR;
        let (_tmp, root, project) = bound_root();
        let dir = root.join(ARCHITECT_DIR);
        for name in ["0", "1", "a", "m", "z", "999999", "zzzz"] {
            std::fs::write(dir.join(format!("{name}.architect-session")), "{")
                .expect("corrupt sidecar");
        }
        assert_eq!(shim_recorded(&root, &project, "tm-a"), Ok(true));
    }

    /// #12378: a sidecar gone by the time it is read (pruned mid-scan; here a
    /// link to a removed file) is skipped, so the scan answers as without it.
    #[test]
    fn a_vanished_sidecar_is_skipped_12378() {
        use trusty_mpm::core::architect_launch::ARCHITECT_DIR;
        let (_tmp, root, project) = bound_root();
        let dir = root.join(ARCHITECT_DIR);
        for name in ["0", "1", "a", "m", "z", "999999", "zzzz"] {
            std::os::unix::fs::symlink(
                dir.join(format!("gone-{name}")),
                dir.join(format!("{name}.architect-session")),
            )
            .expect("dangling sidecar");
        }
        assert_eq!(shim_recorded(&root, &project, "tm-a"), Ok(true));
        assert_eq!(shim_recorded(&root, &project, "tm-b"), Ok(false));
    }

    /// #12378 Fail-Open Check: with no matching record, a sidecar that cannot
    /// be read may be the session's own, so the scan stays `Err`, even when a
    /// vanished one is skipped and others read cleanly.
    #[test]
    fn no_match_and_an_unreadable_sidecar_stays_err_12378() {
        use trusty_mpm::core::architect_launch::ARCHITECT_DIR;
        let (_tmp, root, project) = bound_root();
        let dir = root.join(ARCHITECT_DIR);
        std::os::unix::fs::symlink(dir.join("gone"), dir.join("0.architect-session"))
            .expect("dangling sidecar");
        assert_eq!(shim_recorded(&root, &project, "tm-b"), Ok(false));
        std::fs::write(dir.join("1.architect-session"), "{").expect("corrupt sidecar");
        let got = shim_recorded(&root, &project, "tm-b");
        assert!(
            got.as_ref()
                .is_err_and(|e| e.contains("1.architect-session")),
            "an unreadable sidecar with no match was not Err: {got:?}"
        );
    }

    /// #12378: an absent or unreadable record is asked again, at most
    /// `RECORD_WAIT` times, and the last answer is the result; only a found
    /// record answers at once.
    #[test]
    fn the_record_wait_retries_until_a_found_record_12378() {
        let (attempts, delay) = RECORD_WAIT;
        let n = usize::from(attempts);
        let err = || Err("denied".to_owned());
        let mut err_then_absent = vec![err(); n - 1];
        err_then_absent.push(Ok(false));
        for (answers, asked) in [
            (vec![Ok(false), Ok(false), Ok(true)], 3),
            (vec![err(), Ok(false), Ok(true)], 3),
            (vec![err(); n + 5], n),
            (err_then_absent, n),
            (vec![Ok(false); n + 5], n),
        ] {
            let last = answers[asked - 1].clone();
            let mut queue = answers.into_iter();
            let (mut probes, mut slept) = (0, Vec::new());
            let got = wait_recorded(
                || {
                    probes += 1;
                    queue.next().expect("an answer")
                },
                |d| slept.push(d),
            );
            assert_eq!((got, probes), (last, asked));
            assert_eq!(slept, vec![delay; asked - 1]);
        }
    }

    /// #12378: a shim that records its `claude` after the caller's first read
    /// (an unreadable pane answers "no `claude`" at once) still counts; one
    /// read failed `init` on the remote build host's
    /// `fleet_init_keeps_the_resumed_architect_when_its_pane_cannot_be_read`.
    #[test]
    fn a_shim_record_written_after_the_first_read_counts_12378() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (root, project) = (tmp.path().join("root"), tmp.path().join("arch"));
        std::fs::create_dir_all(&project).expect("project");
        let shim = {
            let (root, project) = (root.clone(), project.clone());
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(300));
                trusty_mpm::core::architect_session::bind_architect(
                    &root,
                    std::process::id(),
                    &project,
                    "tm-a",
                )
            })
        };
        assert_eq!(await_shim_record(&root, &project, "tm-a"), Ok(true));
        shim.join().expect("shim thread").expect("record");
    }

    /// #12378: a corrupt foreign sidecar makes the first scans `Err` until the
    /// slow shim records; the wait answered that `Err` at once and failed it.
    #[test]
    fn a_corrupt_foreign_sidecar_waits_for_a_late_record_12378() {
        use trusty_mpm::core::architect_launch::ARCHITECT_DIR;
        let tmp = tempfile::tempdir().expect("tempdir");
        let (root, project) = (tmp.path().join("root"), tmp.path().join("arch"));
        std::fs::create_dir_all(root.join(ARCHITECT_DIR)).expect("launch dir");
        std::fs::create_dir_all(&project).expect("project");
        std::fs::write(root.join(ARCHITECT_DIR).join("1.architect-session"), "{")
            .expect("corrupt sidecar");
        assert!(shim_recorded(&root, &project, "tm-a").is_err());
        let shim = {
            let (root, project) = (root.clone(), project.clone());
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(300));
                trusty_mpm::core::architect_session::bind_architect(
                    &root,
                    std::process::id(),
                    &project,
                    "tm-a",
                )
            })
        };
        assert_eq!(await_shim_record(&root, &project, "tm-a"), Ok(true));
        shim.join().expect("shim thread").expect("record");
    }
}
