//! `tm internal-spawn-disclaimed` — the pane's macOS TCC disclaim shim (#2997).
//!
//! Why: managed sessions launch `claude` by typing a command into a tmux pane;
//! the pane shell is forked by the shared tmux server, so a disclaim attribute
//! the daemon sets can never reach that `claude` and tccd blames the server.
//! [`crate::cli::Command::InternalSpawnDisclaimed`] (emitted into the pane
//! command by [`trusty_mpm::core::spawn_disclaim::disclaim_pane_command`]) is
//! the tm-owned process the pane routes `claude` through so it can be
//! `posix_spawn`ed WITH the disclaim attribute set.
//! What: [`run`] spawns the given program+args via the shared #3037
//! [`trusty_mpm::core::spawn_disclaim::disclaimed_status`] seam (inherited
//! stdio so `claude` stays interactive in the pane), waits, and exits with the
//! child's code. On macOS it first sets SIGINT/SIGQUIT to SIG_IGN so a pane
//! Ctrl-C reaches only `claude` (which the disclaimed spawn resets to SIG_DFL)
//! and the shim survives to reap and propagate the child's real exit status —
//! the standard wrapper convention. Non-macOS is a plain pass-through spawn (no
//! TCC there, and the shim is never emitted into a pane off macOS).
//! #9092: a launch spec naming the supervisor session is refused before
//! anything spawns; an Architect starts only via `tm fleet init|relaunch`
//! ([`launch_from_spec`]). #11270: an Architect-stamped spec spawns only
//! against the grant a binding launch path issued for it. #12308: that spawn
//! writes the Architect's launch record itself, for the spawned pid and the
//! pane's tmux session ([`launch_from_spec_with`]).
//! Test: `run_rejects_empty_argv`; the disclaim/spawn behaviour is covered by
//! `trusty_mpm::core::spawn_disclaim`'s `disclaimed_status_*` tests, and the
//! wrapped-pane PID discovery + signal topology by
//! `core::process::claude_pid_resolves_through_disclaim_wrapper` (`#[ignore]`)
//! plus the manual macOS pre-merge checks noted on the PR.

use anyhow::Context as _;

/// Whether the raw process argv shows this shim was invoked by its EXACT,
/// full subcommand name — not an abbreviated prefix clap's
/// `infer_subcommands` (#4398) resolved to it.
///
/// Why (#4431 critic review, HIGH): `infer_subcommands` makes clap resolve
/// any unambiguous prefix of a subcommand name to that command, and it walks
/// HIDDEN subcommands too — `#[command(hide = true)]` on
/// `Command::InternalSpawnDisclaimed` only suppresses the name from
/// `--help`, it does not exempt it from prefix matching. Since [`run`]
/// unconditionally `posix_spawn`s `argv[0]` with macOS TCC responsibility
/// disclaimed (#2997), letting an abbreviation (`tm int <program>`, `tm
/// inte`, `tm internal`) reach it would spawn an arbitrary process through
/// this internal, hidden escape hatch. `main` calls this BEFORE dispatching
/// to [`run`], using the raw `std::env::args()` captured before clap ever
/// ran inference — `argv[1]` is the first token the operator actually typed,
/// at the position clap resolved to this variant.
/// What: `true` only when `argv.get(1)` is exactly
/// [`trusty_mpm::core::spawn_disclaim::PANE_DISCLAIM_SUBCOMMAND`].
/// `disclaim_pane_command`'s own self-invocation always emits the full
/// spelling, so this keeps that literal path working unchanged.
/// Test: `invoked_literally_accepts_exact_name`,
/// `invoked_literally_rejects_abbreviated_prefixes`,
/// `invoked_literally_rejects_missing_token`.
pub(crate) fn invoked_literally(argv: &[String]) -> bool {
    argv.get(1).map(String::as_str)
        == Some(trusty_mpm::core::spawn_disclaim::PANE_DISCLAIM_SUBCOMMAND)
}

/// Spawn `argv[0]` with `argv[1..]` disclaimed and exit with its status code.
///
/// Why: this is the leaf of the #2997 fix — the one process that actually sets
/// the `posix_spawn` disclaim attribute on the pane's `claude`, so `claude`
/// becomes its own TCC responsible process instead of the shared tmux server.
/// What: builds a `std::process::Command` from `argv` (stdio left as the
/// default inherit, matching the pane's interactive tty), spawns it through
/// [`trusty_mpm::core::spawn_disclaim::disclaimed_status`] — which disclaims on
/// macOS and is a plain `Command::status()` elsewhere — then
/// `std::process::exit`s with the child's code (127 when it was killed by a
/// signal, mirroring a shell). Never returns `Ok`: it either exits the process
/// or returns the spawn error (an empty `argv`, or a spawn failure such as a
/// missing binary).
/// Test: `run_rejects_empty_argv`.
pub(crate) fn run(argv: Vec<String>) -> anyhow::Result<()> {
    let mut it = argv.into_iter();
    let program = it
        .next()
        .context("internal-spawn-disclaimed requires a program to launch")?;
    let rest: Vec<String> = it.collect();
    let mut cmd = std::process::Command::new(&program);
    cmd.args(&rest);
    let status = spawn_and_wait(&mut cmd, &program, |_| {})?.0;
    // Mirror a shell: propagate the child's exit code; use 127 when it was
    // terminated by a signal (no exit code available).
    std::process::exit(status);
}

/// Run a managed launch from its spec file (#8233).
///
/// Why: the pane can only type a bounded line, so the launch's cwd, argv and
/// environment travel in a mode-0600 file instead. This is the process that
/// reads it — the SAME process the #2997 disclaim contract already put between
/// the pane shell and `claude`, so the parameterisation costs no extra hop and
/// `claude` is still `posix_spawn`ed disclaimed.
/// What: consumes (reads AND deletes) the spec, writes the
/// `<session>.started` sentinel that tells the daemon the pane's SHELL really
/// ran the typed line (#8233 review — tmux accepting keystrokes never proved
/// that), builds the spec's [`std::process::Command`], spawns it disclaimed, and
/// on exit prints the three-way launch report
/// [`trusty_mpm::runtime::launch_report::report_exit`] produces — the behaviour
/// #6766 used to express as an `if`/`elif` shell fragment appended to the typed
/// line. Exits with the child's code.
///
/// The sentinel is written BEFORE the spawn deliberately: it answers "did the
/// shell consume the command", which is true whether or not `claude` then
/// starts, and the two failures need different remedies.
///
/// # Errors
///
/// A spec that is missing, unreadable or corrupt returns an error rather than
/// launching anything, and so does a `program` the OS refuses to spawn. `main`
/// prints it to the pane and exits non-zero, so the pane says what happened and
/// no `claude` starts with half a configuration; the daemon's post-send launch
/// check then marks the record errored.
/// Test: `run_launch_spec_rejects_a_missing_spec`,
/// `run_launch_spec_rejects_a_corrupt_spec`,
/// `run_launch_spec_reports_a_program_that_cannot_be_spawned`,
/// `run_launch_spec_marks_started_before_it_spawns`.
pub(crate) fn run_launch_spec(path: &std::path::Path) -> anyhow::Result<()> {
    // #9092: the root of the daemon's session store.
    // #11821 P3: the configured config dir; `None` on a broken install.toml.
    // #13351: a sandboxed client's grant sits inside the sandbox dir.
    let root = trusty_mpm::runtime::architect_grant::shim_root(
        path,
        trusty_mpm::core::config_base::framework_root_dir(),
        &trusty_mpm::core::launch_home::sandbox_scope(),
    );
    let started = std::time::Instant::now();
    // #11270: the stamp the pane would hand a spec that sets none.
    let inherited = std::env::var_os(trusty_mpm::core::session_profile::SESSION_PROFILE_ENV);
    let (status, code) = launch_from_spec(path, root.as_deref(), inherited.as_deref())?;
    println!(
        "{}",
        trusty_mpm::runtime::launch_report::report_exit(code, started.elapsed())
    );
    std::process::exit(status);
}

/// [`run_launch_spec`] up to the child's exit, under the `~/.trusty-mpm`
/// `root` (`None` when the home directory cannot be resolved), with
/// `inherited` the shim's own `TRUSTY_MPM_SESSION_PROFILE`.
///
/// Why: #9092 — the spec arrives from any path, so a spec naming the
/// supervisor session must not start an Architect outside `tm fleet
/// init|relaunch`; a test drives that against a scratch root without
/// `process::exit`.
/// What: consumes the spec and marks it started (#8233). #9092: a spec with a
/// non-empty `session_id` is refused before the spawn when
/// [`claims_supervisor`](trusty_mpm::session_manager::architect_spawn::claims_supervisor)
/// says it names a `supervisor` record, or cannot say (unreadable store, no
/// home). #11270: a launch whose `claude` would carry the Architect stamp
/// ([`launch_is_architect`](trusty_mpm::runtime::architect_grant::launch_is_architect))
/// spawns only after
/// [`redeem`](trusty_mpm::runtime::architect_grant::redeem) consumed the
/// grant a binding launch path issued for this exact spec; otherwise it is
/// refused before the spawn, naming `tm fleet relaunch`. Otherwise spawns as
/// before and returns `(exit status, raw code)` as [`spawn_and_wait`] does.
/// Test: `an_architect_spec_without_a_grant_is_refused_before_exec_11270`,
/// `a_granted_architect_spec_launches_once_11270`,
/// `a_supervisor_spec_with_markers_stripped_writes_no_record_and_spawns_nothing_9092`,
/// `ordinary_unknown_and_unlisted_specs_still_launch_9092`,
/// `an_unreadable_store_refuses_a_spec_that_names_a_session_9092`.
pub(crate) fn launch_from_spec(
    path: &std::path::Path,
    root: Option<&std::path::Path>,
    inherited: Option<&std::ffi::OsStr>,
) -> anyhow::Result<(i32, Option<i32>)> {
    launch_from_spec_with(path, root, inherited, own_tmux_session, note_on_session)
}

/// [`launch_from_spec`] with `session` the provider of the pane's tmux
/// session name, read once for an Architect launch only, and `note` the tmux
/// runner for the failure note (#12308).
///
/// Why: #12308 — the shim writes the Architect's launch record at spawn, and
/// tests stub the tmux read.
/// What: as [`launch_from_spec`]. For an Architect launch, after the grant is
/// redeemed, `session` must answer a valid session name or the launch is
/// refused with nothing spawned (fail closed). The spawn then calls
/// [`bind_architect`](trusty_mpm::core::architect_session::bind_architect)
/// with the child's pid before the wait. A failed write fails closed: the
/// shim notes the failure on the session (`note`, argv from
/// `fleet::shim_record::set_argv`) so the typing caller fails too, then
/// sends SIGTERM to that spawned pid only, prints the failure and the
/// record path, reaps the child and returns an error (non-zero exit). A
/// non-Architect launch never reads the session and writes no record.
/// Test: `an_architect_launch_records_the_spawned_pid_12308`,
/// `a_failed_session_read_refuses_the_architect_and_spawns_nothing_12308`,
/// `the_callers_later_bind_keeps_one_record_12308`,
/// `a_non_architect_launch_writes_no_record_12308`,
/// `a_failed_record_write_stops_the_child_and_fails_12308`,
/// `a_spawn_failure_after_the_session_read_writes_no_record_12308`.
pub(crate) fn launch_from_spec_with(
    path: &std::path::Path,
    root: Option<&std::path::Path>,
    inherited: Option<&std::ffi::OsStr>,
    session: impl FnOnce() -> Result<String, String>,
    note: impl FnOnce(&[String]) -> Result<(), String>,
) -> anyhow::Result<(i32, Option<i32>)> {
    let spec = trusty_mpm::runtime::launch_spec::LaunchSpec::consume(path)
        .with_context(|| "managed launch aborted: its launch spec could not be used")?;
    // #8233: the pane's shell parsed and ran the launch line — record that before
    // anything else can fail, so a stuck parser is distinguishable from a launch
    // that started and then broke.
    // #8233 review round 2: keyed on the LAUNCH, so a marker from an earlier
    // launch of this same session can never satisfy this one.
    trusty_mpm::runtime::launch_spec::LaunchSpec::mark_started(path, &spec.launch_id);
    // #9092: an Architect starts only via `tm fleet init|relaunch`. Fails
    // closed when a spec names a session whose kind cannot be read.
    let claims = match root {
        Some(root) => {
            trusty_mpm::session_manager::architect_spawn::claims_supervisor(root, &spec.session_id)
        }
        None if spec.session_id.trim().is_empty() => Ok(false),
        None => Err("the home directory cannot be resolved".to_owned()),
    }
    .map_err(|why| {
        anyhow::anyhow!(
            "managed launch of session {} aborted: cannot tell whether it is the Architect's: \
             {why}",
            spec.session_id
        )
    })?;
    if claims {
        anyhow::bail!(
            "managed launch of session {} refused: it is the supervisor (Architect) session, \
             which starts only through `tm fleet init` or `tm fleet relaunch`",
            spec.session_id
        );
    }
    // #11270: an Architect `claude` starts only from a launch path that binds it.
    let mut bind_to = None;
    if trusty_mpm::runtime::architect_grant::launch_is_architect(&spec, inherited) {
        let root = root
            .ok_or_else(|| "the home directory cannot be resolved".to_owned())
            .and_then(|root| {
                trusty_mpm::runtime::architect_grant::redeem(root, &spec).map(|()| root)
            })
            .map_err(|why| {
                anyhow::anyhow!(
                    "managed launch refused: it would start the Architect, and only a tm launch \
                     path that binds it may ({why}); nothing was started. Run `tm fleet \
                     relaunch` to start the Architect bound"
                )
            })?;
        // #12308: the record needs the pane's session; no session, no spawn.
        let session = session()
            .and_then(|s| {
                trusty_mpm::core::architect_session::validate_session_name(&s).map(|()| s)
            })
            .map_err(|why| {
                anyhow::anyhow!(
                    "managed launch refused: it would start the Architect, and its tmux session \
                     cannot be read for the launch record ({why}); nothing was started. Run `tm \
                     fleet relaunch` to start the Architect bound"
                )
            })?;
        bind_to = Some((root, session));
    }
    let mut cmd = spec.to_command();
    let mut unrecorded = None;
    let launched = spawn_and_wait(&mut cmd, &spec.program, |pid| {
        // #12308: record the Architect at spawn, so a typing caller that dies
        // before its own bind cannot leave it unrecorded.
        let Some((root, session)) = &bind_to else {
            return;
        };
        if let Err(why) =
            trusty_mpm::core::architect_session::bind_architect(root, pid, &spec.cwd, session)
        {
            // #12308: fail closed (Architect ruling) — an unrecorded Architect
            // must not run. SIGTERM only the pid this spawn returned; it is
            // our unreaped child, so the pid cannot name another process.
            let record = trusty_mpm::core::architect_launch::ARCHITECT_RECORDS.path(root, pid);
            // #12308: note first, so the caller that never sees this `claude`
            // still fails; the note cannot outlive a running `claude`.
            let argv = super::fleet::shim_record::set_argv(session, pid, &why);
            let noted = note(&argv).map_or_else(|e| format!("NOT noted: {e}"), |()| "noted".into());
            // SAFETY: kill(2) on our own unreaped child's pid.
            let sent = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) } == 0;
            eprintln!(
                "error: cannot write the Architect launch record {} ({why}); stopped the \
                 Architect `claude` (pid {pid}, SIGTERM {}; tmux session {session} {noted}). \
                 Run `tm fleet relaunch`",
                record.display(),
                if sent { "sent" } else { "FAILED" }
            );
            unrecorded = Some((why, record, pid));
        }
    })?;
    // #12308 (Fail-Open Check): a failed record write always ends non-zero.
    if let Some((why, record, pid)) = unrecorded {
        anyhow::bail!(
            "managed launch failed: cannot write the Architect launch record {} ({why}), so the \
             Architect `claude` (pid {pid}) was stopped. Run `tm fleet relaunch` to start the \
             Architect bound",
            record.display()
        );
    }
    Ok(launched)
}

/// Run the shim's failure note `argv` on the pane's own tmux server (#12308).
///
/// What: `tmux <argv>` with the pane's `$TMUX`, as [`own_tmux_session`];
/// `Err` when tmux cannot run or fails.
/// Test: `a_failed_record_write_stops_the_child_and_fails_12308` (through the
/// injected runner; this live call needs a tmux pane).
fn note_on_session(argv: &[String]) -> Result<(), String> {
    let out = trusty_mpm::core::spawn_disclaim::disclaimed_output("tmux", argv)
        .map_err(|e| format!("tmux set-environment: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "tmux set-environment failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

/// The tmux session of the shim's own pane (`$TMUX_PANE`).
///
/// Why: #12308 — the shim writes the Architect's launch record, whose sidecar
/// names the session; the pane the shim runs in is that session.
/// What: `tmux display-message -p -t $TMUX_PANE '#{session_name}'`, trimmed.
/// `Err` when `TMUX_PANE` is unset, tmux cannot run or fails, or the name is
/// empty.
/// Test: `a_failed_session_read_refuses_the_architect_and_spawns_nothing_12308`
/// (through the injected provider; this live read needs a tmux pane).
fn own_tmux_session() -> Result<String, String> {
    let pane = std::env::var("TMUX_PANE")
        .map_err(|_| "TMUX_PANE is not set, so this is not a tmux pane".to_owned())?;
    let args = ["display-message", "-p", "-t", &pane, "#{session_name}"].map(str::to_owned);
    let out = trusty_mpm::core::spawn_disclaim::disclaimed_output("tmux", &args)
        .map_err(|e| format!("tmux display-message: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "tmux display-message -t {pane} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let name = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if name.is_empty() {
        return Err(format!("tmux names no session for pane {pane}"));
    }
    Ok(name)
}

/// Spawn `cmd` disclaimed, wait, and report its status two ways.
///
/// Why: both shim forms need the same SIGINT/SIGQUIT discipline and the same
/// disclaimed spawn; only what they do with the result differs.
/// What: returns `(exit_code_for_process_exit, raw_exit_code)` — the first is
/// 127 for a signal death (mirroring a shell), the second is `None` there so
/// [`trusty_mpm::runtime::launch_report::report_exit`] can tell the cases apart.
/// #12308: `on_spawn` gets the child's pid between the spawn and the wait.
/// Test: exercised by both `run` forms; the disclaim behaviour by
/// `trusty_mpm::core::spawn_disclaim`'s `disclaimed_status_*` tests.
fn spawn_and_wait(
    cmd: &mut std::process::Command,
    program: &str,
    on_spawn: impl FnOnce(u32),
) -> anyhow::Result<(i32, Option<i32>)> {
    // #2997 review: ignore SIGINT/SIGQUIT in the shim so a pane Ctrl-C (or
    // Ctrl-\) reaches only `claude` — which the disclaimed spawn resets to
    // SIG_DFL so it installs its own handlers (see
    // `spawn_disclaim::macos::status`) — and the shim SURVIVES to reap the
    // child and propagate its real exit status. Without this the shim and
    // `claude` share the foreground process group, so the signal would kill
    // the shim (default disposition) out from under `claude`, orphaning it.
    // The standard wrapper convention (à la `nohup`/`system(3)`). macOS-only
    // to match where the child-side SIG_DFL reset actually happens (the shim
    // is only ever emitted into a pane on macOS).
    #[cfg(target_os = "macos")]
    // SAFETY: setting SIG_IGN for two async-signal-safe signals before any
    // child exists; no handler state is shared.
    unsafe {
        libc::signal(libc::SIGINT, libc::SIG_IGN);
        libc::signal(libc::SIGQUIT, libc::SIG_IGN);
    }

    let status = trusty_mpm::core::spawn_disclaim::disclaimed_status_with_pid(cmd, on_spawn)
        .with_context(|| format!("failed to spawn `{program}` (disclaimed)"))?;

    Ok((status.code().unwrap_or(127), status.code()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use trusty_common::install_paths::MPM_DIR_NAME;

    /// This launch's id — #8233 keys the sentinel on the LAUNCH, not the
    /// session, so a marker from an earlier launch cannot satisfy a later one.
    const TEST_LAUNCH_ID: &str = "aaaabbbbccccddddeeeeffff00001111";

    /// [`launch_from_spec`] under a scratch `~/.trusty-mpm` in `home`, so no
    /// test reads the real session store (#9092).
    fn launch_in(
        home: &std::path::Path,
        spec: &std::path::Path,
    ) -> anyhow::Result<(i32, Option<i32>)> {
        launch_from_spec(spec, Some(&home.join(MPM_DIR_NAME)), None)
    }

    /// Write a spec naming `program` into `dir`, and return its path.
    ///
    /// Why: both cases below need a spec that decodes cleanly, so the only
    /// thing under test is what happens AFTER it is consumed.
    /// Test: `run_launch_spec_reports_a_program_that_cannot_be_spawned`,
    /// `run_launch_spec_marks_started_before_it_spawns`.
    fn spec_naming(dir: &std::path::Path, program: &str) -> std::path::PathBuf {
        let spec = trusty_mpm::runtime::launch_spec::LaunchSpec {
            session_id: "11111111-2222-3333-4444-555555555555".to_owned(),
            launch_id: TEST_LAUNCH_ID.to_owned(),
            cwd: dir.to_path_buf(),
            program: program.to_owned(),
            args: Vec::new(),
            env_unset: Vec::new(),
            env_set: Vec::new(),
        };
        spec.write_in(dir).expect("write the spec")
    }

    /// #8233 review (MEDIUM): the "program cannot be spawned" arm had no test.
    /// It is the arm a `claude` deleted between resolution and launch takes, and
    /// it must ERROR — `main` prints that into the pane and exits non-zero —
    /// rather than exiting 0 and leaving the daemon to believe a runtime started.
    #[test]
    fn run_launch_spec_reports_a_program_that_cannot_be_spawned() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = spec_naming(
            dir.path(),
            &dir.path().join("no-such-claude").to_string_lossy(),
        );

        let err = launch_in(dir.path(), &path).expect_err("an unspawnable program must error");

        assert!(
            err.to_string().contains("failed to spawn"),
            "the pane must be told the program could not start: {err:#}"
        );
    }

    /// #8233 review: the sentinel answers "did the pane's SHELL run the line",
    /// which is true even when the launch then fails. Writing it only on the
    /// success path would make every real launch failure look like a stuck
    /// parser — so it must already be there when the spawn arm errors.
    #[test]
    fn run_launch_spec_marks_started_before_it_spawns() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = spec_naming(
            dir.path(),
            &dir.path().join("no-such-claude").to_string_lossy(),
        );

        let _ = launch_in(dir.path(), &path);

        let marker = trusty_mpm::runtime::launch_spec::LaunchSpec::started_marker_in(
            dir.path(),
            TEST_LAUNCH_ID,
        );
        assert!(
            marker.exists(),
            "the sentinel must record that the shell reached the shim: {}",
            marker.display()
        );
    }

    #[test]
    fn run_rejects_empty_argv() {
        // No program token → a clear error rather than a panic or a spawn of "".
        let err = run(Vec::new()).expect_err("empty argv must error");
        assert!(
            err.to_string().contains("requires a program"),
            "unexpected error: {err}"
        );
    }

    /// #4431 critic HIGH fix: the exact, full subcommand name — the only form
    /// `disclaim_pane_command`'s own self-invocation ever emits — must keep
    /// passing the guard.
    #[test]
    fn invoked_literally_accepts_exact_name() {
        let argv = vec![
            "tm".to_string(),
            "internal-spawn-disclaimed".to_string(),
            "claude".to_string(),
            "-p".to_string(),
        ];
        assert!(invoked_literally(&argv));
    }

    /// #4431 critic HIGH fix: `infer_subcommands` (#4398) makes clap resolve
    /// any of these abbreviated prefixes to `Command::InternalSpawnDisclaimed`
    /// (hidden subcommands are inferred too) — the guard must reject every
    /// one of them so none can reach the disclaimed-spawn leaf.
    #[test]
    fn invoked_literally_rejects_abbreviated_prefixes() {
        for prefix in ["int", "inte", "internal"] {
            let argv = vec!["tm".to_string(), prefix.to_string(), "claude".to_string()];
            assert!(
                !invoked_literally(&argv),
                "abbreviated prefix {prefix:?} must not pass the literal-invocation guard"
            );
        }
    }

    /// A bare `tm` (no subcommand token at all) must not panic or vacuously
    /// pass — `argv.get(1)` is `None`, which never equals the literal name.
    #[test]
    fn invoked_literally_rejects_missing_token() {
        let argv = vec!["tm".to_string()];
        assert!(!invoked_literally(&argv));
    }

    /// #8233 fail-closed: a spec that is not there must produce an ERROR — the
    /// pane then shows it and nothing is launched. Silently launching a bare
    /// `claude` would be the truncated-command failure in a new disguise.
    #[test]
    fn run_launch_spec_rejects_a_missing_spec() {
        let dir = tempfile::tempdir().expect("tempdir");
        let err = launch_in(dir.path(), &dir.path().join("absent.json"))
            .expect_err("a missing spec must abort the launch");
        assert!(
            format!("{err:#}").contains("managed launch aborted"),
            "the pane must be told what happened: {err:#}"
        );
    }

    /// #8233 fail-closed: a spec that is present but undecodable must abort too
    /// — a partially-applied environment is worse than no launch.
    #[test]
    fn run_launch_spec_rejects_a_corrupt_spec() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("corrupt.json");
        std::fs::write(&path, b"{\"session_id\":").expect("seed");
        let err = launch_in(dir.path(), &path).expect_err("a corrupt spec must abort the launch");
        assert!(
            format!("{err:#}").contains("managed launch aborted"),
            "the pane must be told what happened: {err:#}"
        );
    }
}

#[cfg(test)]
#[path = "spawn_disclaimed_architect_tests.rs"]
mod architect_tests;
