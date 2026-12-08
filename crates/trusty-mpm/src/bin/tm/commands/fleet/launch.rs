//! Start the Architect's session detached, and read it back (#8436).
//!
//! Why: `tm connect` names its tmux session through the daemon and then takes
//! over the terminal. The Architect needs a fixed name — the P1 poller sends
//! keys to `ARCHITECT_SESSION`, default `tm-architect` — and `tm fleet init`
//! must return, also when a PM runs it.
//! What: [`start`] runs `tm connect`'s preparation seams (framework deploy,
//! config-dir relocation, prompt, scoped MCP), refuses unless the profile
//! resolves to supervisor, creates the named session (`tm-architect` unless
//! `--session` chose another, #8878 R1) detached in the project and types the
//! `claude` line on the `opus` alias. It records the launch stamp in the tmux
//! session environment, where [`launch_stamp`] reads it, and records the
//! `claude` it started, with the session name, as the Architect's process
//! ([`record_process`], #8878 ruling A). #8981: the `claude` line resumes the
//! Architect's recorded conversation when one checks out, and carries
//! `--remote-control` ([`architect_args`]). A resumed `claude` proven gone
//! within [`RESUME_SETTLE`] is a failed resume: the session is killed, the
//! conversation record cleared, and the launch fails, so the next run starts
//! fresh. A pane that cannot be read twice keeps both, with a warning
//! ([`resume_check`]). Daemon registration is not here: `fleet::run`
//! registers a bound Architect after the poller step (`register`, #8942).
//! #9092: [`prepare_restart`] runs the same path in the existing session for
//! `tm fleet relaunch` (`relaunch`).
//! Test: `fleet_init_launches_the_architect_and_status_is_complete`,
//! `fleet_init_resumes_the_prior_conversation_after_the_record_is_gone`,
//! `fleet_init_clears_the_conversation_record_when_the_resume_fails`,
//! `fleet_init_keeps_the_resumed_architect_when_its_pane_cannot_be_read`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use trusty_mpm::core::architect_conversation::{self, ConversationStart};
use trusty_mpm::core::architect_session;
use trusty_mpm::core::process::PaneClaude;
use trusty_mpm::core::session_profile::{self, SESSION_PROFILE_ENV};
use trusty_mpm::core::tmux::{self, TmuxCommand};
use trusty_mpm::core::twin_identity::ArmingRecord;

/// The Architect's default tmux session; the P1 poller's `ARCHITECT_SESSION`
/// default. `--session` overrides it (#8878 R1).
pub(crate) const ARCHITECT_SESSION: &str = architect_session::DEFAULT_ARCHITECT_SESSION;

/// How long a resumed `claude` must stay up before the resume counts (#8981).
///
/// A `claude --resume` that cannot load its conversation exits within a
/// second or two; a resume that dies later is caught on the next run.
pub(crate) const RESUME_SETTLE: Duration = Duration::from_secs(5);

/// The pause before [`resume_check`] asks an unreadable pane once more.
const REPROBE: Duration = Duration::from_millis(500);

/// What tmux reports about one session and its first pane (#8436 P4 fix).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PaneState {
    /// No session of that exact name runs, or no tmux server runs.
    Absent,
    /// The session runs in this directory and its pane's process is alive.
    Live(PathBuf),
    /// The session runs in this directory but its pane's process exited; a
    /// `remain-on-exit on` pane stays after a crash.
    Dead(PathBuf),
    /// tmux could not be asked, or gave an answer that cannot be read.
    Unknown(String),
}

impl PaneState {
    /// The session's directory when the session exists, live pane or dead.
    pub(crate) fn dir(self) -> Option<PathBuf> {
        match self {
            Self::Live(dir) | Self::Dead(dir) => Some(dir),
            Self::Absent | Self::Unknown(_) => None,
        }
    }
}

/// The fleet's tmux server name, or the refusal as an `io::Error` (#10701).
fn server() -> std::io::Result<&'static str> {
    trusty_mpm::core::tmux_access::fleet_server()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e))
}

/// Run raw tmux `argv` on the fleet's server, never on the one an inherited
/// `$TMUX` names (#10701).
///
/// What: `-L <`[`FLEET_SERVER`](trusty_mpm::core::tmux_access::FLEET_SERVER)`>`
/// ahead of `argv`; with no server, `Err` and no spawn.
/// Test: `fleet_init_never_reaches_the_server_an_inherited_tmux_names_10701`.
pub(crate) fn run_fleet_argv(argv: &[String]) -> std::io::Result<std::process::Output> {
    let argv = trusty_mpm::core::tmux_server::server_argv(Some(server()?), argv.iter().cloned());
    tmux::run_tmux_argv(&argv)
}

/// [`run_fleet_argv`] for a typed command (#10701).
fn run_fleet(cmd: &TmuxCommand) -> std::io::Result<std::process::Output> {
    tmux::run_tmux_on(&tmux::resolve_tmux_binary_or_bare(), Some(server()?), cmd)
}

/// Whether a `claude` runs in `session`'s pane, read on the fleet's server
/// (#10701: `process::pane_claude` asks the server `$TMUX` names).
///
/// What: the pane's `#{pane_pid}`, then [`trusty_mpm::core::process::harness_under_pane`].
/// A pane that cannot be read is [`PaneClaude::Unknown`].
/// Test: `fleet_relaunch_restarts_the_architect_and_rebinds_it`.
pub(crate) fn pane_claude(session: &str) -> PaneClaude {
    let target = tmux::TmuxTarget::session(session);
    let pid = run_fleet_argv(&tmux::display_message_argv(Some(&target), "#{pane_pid}"))
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| {
            String::from_utf8_lossy(&out.stdout)
                .trim()
                .parse::<u32>()
                .ok()
        });
    match pid {
        Some(pid) => trusty_mpm::core::process::harness_under_pane(pid, "claude"),
        None => PaneClaude::Unknown,
    }
}

/// tmux session `name`'s directory and whether its first pane is dead.
///
/// Why: status and the one-Architect check need to know whether the running
/// session is THIS project's; the poller check also needs to know that the
/// process in it still runs, because a session alone reads a crashed poller
/// as running.
/// What: one `display-message -p -t =<name>: '#{pane_dead} #{session_path}'`.
/// Empty output, or a failure because no server runs, is [`PaneState::Absent`];
/// any other failure or answer is [`PaneState::Unknown`]. The path is
/// canonicalized when it can be.
/// Test: `a_pane_answer_parses_to_its_state`,
/// `fleet_init_fails_when_the_poller_pane_is_dead`.
pub(crate) fn pane_state(name: &str) -> PaneState {
    let argv = [
        "display-message",
        "-p",
        "-t",
        &tmux::exact_window_target(name),
        "#{pane_dead} #{session_path}",
    ]
    .map(str::to_owned);
    // #10701: on the fleet's server only.
    let out = match run_fleet_argv(&argv) {
        Ok(out) => out,
        Err(err) => return PaneState::Unknown(format!("cannot run tmux: {err}")),
    };
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        if ["no server running", "error connecting to"]
            .iter()
            .any(|m| err.contains(m))
        {
            return PaneState::Absent;
        }
        return PaneState::Unknown(format!("tmux display-message failed: {err}"));
    }
    parse_pane(&String::from_utf8_lossy(&out.stdout))
}

/// Parse [`pane_state`]'s `<pane_dead> <session_path>` answer.
pub(crate) fn parse_pane(answer: &str) -> PaneState {
    let answer = answer.trim_end_matches(['\n', '\r']);
    if answer.trim().is_empty() {
        return PaneState::Absent;
    }
    let canonical = |path: &str| {
        let path = PathBuf::from(path);
        std::fs::canonicalize(&path).unwrap_or(path)
    };
    match answer.split_once(' ') {
        Some(("0", path)) if !path.is_empty() => PaneState::Live(canonical(path)),
        Some(("1", path)) if !path.is_empty() => PaneState::Dead(canonical(path)),
        _ => PaneState::Unknown(format!("unreadable tmux answer {answer:?}")),
    }
}

/// The profile stamp recorded on the running session `name`, if any.
///
/// Why: the stamp itself lives in the `claude` process environment, which
/// `tm` cannot read portably; [`start`] records the same value in the tmux
/// session environment table.
/// What: `show-environment -t =<name> TRUSTY_MPM_SESSION_PROFILE`,
/// parsed from `KEY=value`; `None` when unset or no session runs.
/// Test: `fleet_init_launches_the_architect_and_status_is_complete`.
pub(crate) fn launch_stamp(name: &str) -> Option<String> {
    let argv = tmux::show_environment_argv(Some(name), SESSION_PROFILE_ENV);
    // #10701: on the fleet's server only.
    let out = run_fleet_argv(&argv).ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    text.trim()
        .strip_prefix(SESSION_PROFILE_ENV)
        .and_then(|rest| rest.strip_prefix('='))
        .map(str::to_owned)
}

/// The `claude` PID in session `name`: one probe, no retry (#8878 R1).
///
/// Test: `fleet_init_with_a_session_override_names_every_session`.
pub(crate) fn claude_pid(name: &str) -> Option<u32> {
    // #10701: on the fleet's server; no server, no probe.
    let server = server().ok()?;
    trusty_mpm::core::process::find_claude_pid_in_tmux_on(Some(server), name, 1, Duration::ZERO)
}

/// Start the Architect's session in `dir`, detached.
///
/// Why: acceptance 1 of #8436 — a running supervisor session on the Opus
/// tier alias, with no manual follow-up.
/// What: see the module doc. Fails before creating the session when the
/// profile would resolve to PM; kills the session when the `claude` line
/// cannot be sent. `home` is the user home every write goes under; `session`
/// is the validated session name. Returns the [`record_process`] outcome and
/// how the conversation started (#8981). A failed resume ([`resume_check`])
/// kills the session, clears the conversation record and is `Err`. #10448: a
/// launch record that does not land ([`Unbound::NotRecorded`]) kills the
/// session and is `Err`.
/// Test: `fleet_init_launches_the_architect_and_status_is_complete`,
/// `fleet_init_fails_and_stops_the_architect_when_its_record_cannot_be_written`,
/// `fleet_init_fails_and_stops_the_architect_when_its_grant_cannot_be_written_11270`,
/// `fleet_init_with_a_session_override_names_every_session`,
/// `fleet_init_resumes_the_prior_conversation_after_the_record_is_gone`,
/// `fleet_init_clears_the_conversation_record_when_the_resume_fails`.
pub(crate) fn start(dir: &Path, home: &Path, session: &str) -> anyhow::Result<Launched> {
    Prepared::new(dir, home, session)?.send(Pane::Create)
}

/// Prepare a new Architect `claude` for the existing `session`; the returned
/// [`Pending`] starts it there (#9092).
///
/// Why: `tm fleet relaunch` must start the new `claude` with the flags `init`
/// uses, so it shares [`start`]'s launch path instead of copying it. Every
/// refusal of that path must come before the old `claude` is stopped (#9092
/// critic HIGH), so the preparation runs first and touches no tmux session.
/// What: the preparation half of [`start`] now; the [`Pending`] is the send
/// half without creating the session and without killing it when the
/// `claude` line cannot be sent or the resume fails ([`settle_resume`]). The
/// caller runs it once it has stopped the old `claude` and proved the pane
/// holds none.
/// Test: `fleet_relaunch_restarts_the_architect_and_rebinds_it`,
/// `relaunch_stops_nothing_when_the_launch_cannot_be_prepared`,
/// `fleet_relaunch_keeps_the_session_when_the_resume_fails`.
pub(crate) fn prepare_restart(dir: &Path, home: &Path, session: &str) -> anyhow::Result<Pending> {
    let prepared = Prepared::new(dir, home, session)?;
    Ok(Box::new(move || prepared.send(Pane::Existing)))
}

/// What [`start`] and a [`Pending`] return: the [`record_process`] outcome
/// and how the conversation started (#8981).
pub(crate) type Launched = (Result<ArmingRecord, Unbound>, ConversationStart);

/// Why [`record_process`] left the Architect unbound (#10448).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Unbound {
    /// No `claude` was found under the pane shell, as for an npm/node
    /// `claude` (#8436 P4 item 8); `init` warns.
    NoClaude(String),
    /// A `claude` was found but its launch record did not land or read back;
    /// fatal for `init` and `relaunch`.
    NotRecorded(String),
    /// #12308: the launch shim could not write the record for the `claude`
    /// at `pid` and stopped it (`super::shim_record`); fatal as `NotRecorded`.
    ShimStopped { pid: u32, why: String },
    /// #12378: no `claude` was found and the shim's record note could not be
    /// read, so a shim that stopped its unrecorded `claude` cannot be ruled
    /// out; fatal as `NotRecorded`.
    NoteUnread(String),
    /// #12378: no `claude` was found, no note was set, and no live process
    /// holds the shim's launch record for the session, so the shim may have
    /// stopped an unrecorded `claude` without noting it; fatal as `NotRecorded`.
    NoShimRecord(String),
}

impl std::fmt::Display for Unbound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoClaude(why)
            | Self::NotRecorded(why)
            | Self::ShimStopped { why, .. }
            | Self::NoteUnread(why)
            | Self::NoShimRecord(why) => f.write_str(why),
        }
    }
}

/// A prepared relaunch: starts the `claude` in the existing session (#9092).
pub(crate) type Pending = Box<dyn FnOnce() -> anyhow::Result<Launched>>;

/// Whether [`Prepared::send`] creates the session or types into an existing one.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pane {
    /// `tm fleet init`: create the session exclusively.
    Create,
    /// `tm fleet relaunch` (#9092): the session exists with an idle shell.
    Existing,
}

/// Everything a launch needs before it touches tmux (#9092).
struct Prepared {
    dir: PathBuf,
    home: PathBuf,
    session: String,
    profile: session_profile::SessionProfile,
    claude_spec: trusty_mpm::runtime::launch_spec::LaunchSpec,
    spec_dir: PathBuf,
    workdir: String,
    root: PathBuf,
    conversation: ConversationStart,
}

impl Prepared {
    /// The preparation half of the one Architect launch path: every refusal
    /// of [`start`] before the session is created.
    fn new(dir: &Path, home: &Path, session: &str) -> anyhow::Result<Self> {
        require_architect(dir, session)?;
        // #10459: before any write — the guard's `onFailure` needs v2.1.295.
        trusty_mpm::core::architect_claude_version::require_architect_claude_version()?;
        match trusty_mpm::core::session_launch::prepare_isolated_session_under(
            dir,
            None,
            Some(home),
        ) {
            Ok(report) => {
                for err in &report.roster_errors {
                    eprintln!(
                        "warning: roster provisioning gap for {}: {err}",
                        dir.display()
                    );
                }
            }
            Err(err) if err.is_fatal() => bail!("{err}"),
            Err(err) => eprintln!(
                "warning: session prep failed for {} (non-fatal): {err}",
                dir.display()
            ),
        }
        let config_dir = crate::commands::launch_home::relocate_config_dir(dir, Some(home));
        // #9012: the PM instructions are runtime content; none refuses here.
        let content = trusty_mpm::core::content_source::framework_content_for(dir)
            .map_err(|err| anyhow::anyhow!("cannot compose the PM instructions: {err}"))?;
        let cli = trusty_mpm::core::session_launch::cli_launch(&content, dir, None);
        if !cli.profile.is_architect() {
            bail!("{}", pm_refusal(dir, session));
        }
        let config = trusty_mpm::core::config::MpmConfig::load_effective_default(Some(dir));
        let model = session_profile::launch_model(cli.profile, &config);
        // #8286: the same shared refusal as every other PM launch.
        let prompt = trusty_mpm::core::model_inject::write_pm_prompt_file_in(
            &std::env::temp_dir(),
            &cli.prompt,
            dir,
            "launch",
        )?;
        // #8988: an Architect dir sits at depth 1, so it resolves no owner.
        // #8992: the profile is passed anyway; an Architect never gets skills/tools.
        // #10102: the Architect's unsandboxed policy, verified, or no launch.
        crate::commands::launch_home::apply_sandbox(
            dir,
            Some(home),
            config_dir.as_deref(),
            cli.profile,
        )?;
        let files = crate::commands::launch_home::launch_files(
            dir,
            config_dir.as_deref(),
            Some(home),
            cli.profile,
        )?;
        // #8308: the launch travels in a spec under `home`; the pane types a short line.
        // #10127: the Architect lockdown rides in that spec; its error refuses the launch.
        let mut claude_spec = crate::commands::launch::launch_claude_spec(
            dir,
            trusty_mpm::core::alt_screen::operator_config_root().as_deref(),
            &model,
            Some(prompt.as_path()),
            config_dir.as_deref(),
            &cli.env,
            &files,
        )?;
        // #8981: the conversation id comes from tm's own record, which outlives
        // the daemon's session record.
        // #11821 P3: the configured config dir.
        let root = trusty_mpm::core::config_base::framework_root_under(home);
        let conversation =
            architect_conversation::resolve_conversation(&root, dir, config_dir.as_deref());
        claude_spec
            .args
            .extend(architect_args(&conversation, session));
        let spec_dir = crate::commands::launch::launch_spec_dir(Some(home))?;
        let workdir = dir
            .to_str()
            .context("the Architect directory is not valid UTF-8")?
            .to_owned();
        Ok(Self {
            dir: dir.to_path_buf(),
            home: home.to_path_buf(),
            session: session.to_owned(),
            profile: cli.profile,
            claude_spec,
            spec_dir,
            workdir,
            root,
            conversation,
        })
    }

    /// The send half: create the session for `init`, then stamp it, type the
    /// `claude` line, record the process and check a resume.
    fn send(self, pane: Pane) -> anyhow::Result<Launched> {
        let Self {
            dir,
            home,
            session,
            profile,
            claude_spec,
            spec_dir,
            workdir,
            root,
            conversation,
        } = self;
        let (dir, home, session) = (dir.as_path(), home.as_path(), session.as_str());
        if pane == Pane::Create {
            // #10701: the session goes on the fleet's server, never `$TMUX`'s.
            let created = server()
                .and_then(|server| {
                    tmux::create_managed_session_on(
                        None,
                        Some(server),
                        session,
                        Some(&workdir),
                        false,
                    )
                })
                .with_context(|| format!("failed to run tmux to create {session}"))?;
            if !created.output.status.success() {
                bail!(
                    "tmux refused to create {session}: {}",
                    String::from_utf8_lossy(&created.output.stderr).trim()
                );
            }
        }
        if let Err(err) = stamp_and_send(&profile, &claude_spec, &spec_dir, session, &root) {
            // #9092: a relaunch never kills a session it did not create.
            if pane == Pane::Create {
                let _ = run_fleet(&TmuxCommand::KillSession {
                    name: session.to_owned(),
                });
            }
            return Err(err);
        }
        // #8981: a fresh conversation's id is recorded only once `claude` was
        // started under it; a failed write means the next launch starts fresh.
        if let ConversationStart::Fresh { id, .. } = &conversation
            && let Err(err) = architect_conversation::record_conversation(&root, dir, id)
        {
            eprintln!(
                "warning: conversation {id} was NOT recorded, so the next launch starts fresh: \
             {err}"
            );
        }
        // #12308: the shim's own failed record write outranks this bind.
        // #12378: no note, no `claude`: the shim's own launch record decides.
        let binding = super::shim_record::overlay(
            record_process(dir, home, session),
            session,
            run_fleet_argv,
            || super::shim_record::await_shim_record(&root, dir, session),
        );
        // #8981 critic HIGH: a dead resume must not be retried by every later run.
        if let ConversationStart::Resume(id) = &conversation {
            let check = resume_check(&binding, || pane_claude(session), std::thread::sleep);
            settle_resume(check, &root, id, session, pane)?;
        }
        // #10448: an unrecorded Architect is denied every anchor write, so
        // init never leaves one running; a relaunch stops its own (`relaunch`).
        if pane == Pane::Create
            && let Some(why) = fails_init(&binding)
        {
            let killed = match kill_session(session) {
                Ok(()) => format!("killed tmux session {session}, so no Architect runs unbound"),
                Err(err) => format!(
                    "could NOT kill tmux session {session}, so its `claude` may run unbound; run \
                     `tmux kill-session -t ={session}` ({err})"
                ),
            };
            bail!(
                "the Architect was started but NOT bound ({why}); {killed}. Fix the cause and run \
                 `tm fleet init` again"
            );
        }
        Ok((binding, conversation))
    }
}

/// Why `binding` fails `tm fleet init`, or `None` when it only warns.
///
/// Why: #10448 — an unrecorded Architect must not run, so `init` kills its
/// session and exits 1; only a plain [`Unbound::NoClaude`] stays a warning.
/// What: the reason of a `NotRecorded`, `ShimStopped`, `NoteUnread` or
/// `NoShimRecord` binding; `None` for a bound one or a `NoClaude`.
/// Test: `an_unread_note_with_no_claude_fails_init_12378`,
/// `no_note_and_no_shim_record_fails_init_12378`.
pub(crate) fn fails_init(binding: &Result<ArmingRecord, Unbound>) -> Option<&str> {
    match binding {
        Ok(_) | Err(Unbound::NoClaude(_)) => None,
        // #12378: an unread note may hide a shim-stopped `claude`.
        Err(
            Unbound::NotRecorded(why)
            | Unbound::ShimStopped { why, .. }
            | Unbound::NoteUnread(why)
            | Unbound::NoShimRecord(why),
        ) => Some(why),
    }
}

/// What [`resume_check`] found in the resumed Architect's pane (#8981).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ResumeCheck {
    /// A `claude` runs in the pane.
    Running,
    /// Proven: no `claude` runs in the pane, for the reason given.
    Failed(String),
    /// tmux or the process table could not be read, twice.
    Unknown,
}

/// Whether the resumed `claude` in the session is running (#8981 critic MEDIUM).
///
/// Why: `find_claude_pid_in_tmux` answers `None` both for "no `claude`" and
/// for "tmux or ps could not be read", and the old check killed a live
/// Architect and dropped its record on the second.
/// What: `probe` is a three-state [`PaneClaude`] read; an `Unknown` answer is
/// asked once more after [`REPROBE`]. When [`record_process`] found no
/// `claude` (`binding` is `Err`), an `Absent` pane fails with that reason.
/// Otherwise the pane is read again after [`RESUME_SETTLE`]: `Absent` fails,
/// `Present` runs. Only a proven `Absent` is [`ResumeCheck::Failed`]; two
/// `Unknown` answers are [`ResumeCheck::Unknown`].
/// Test: `a_resume_fails_only_on_a_proven_absent_claude`.
pub(crate) fn resume_check(
    binding: &Result<ArmingRecord, Unbound>,
    mut probe: impl FnMut() -> PaneClaude,
    mut sleep: impl FnMut(Duration),
) -> ResumeCheck {
    let mut read = |sleep: &mut dyn FnMut(Duration)| match probe() {
        PaneClaude::Unknown => {
            sleep(REPROBE);
            probe()
        }
        seen => seen,
    };
    if let Err(why) = binding {
        match read(&mut sleep) {
            PaneClaude::Absent => return ResumeCheck::Failed(why.to_string()),
            PaneClaude::Unknown => return ResumeCheck::Unknown,
            PaneClaude::Present => {}
        }
    }
    sleep(RESUME_SETTLE);
    match read(&mut sleep) {
        PaneClaude::Present => ResumeCheck::Running,
        PaneClaude::Unknown => ResumeCheck::Unknown,
        PaneClaude::Absent => ResumeCheck::Failed(format!(
            "`claude` exited within {} s of starting",
            RESUME_SETTLE.as_secs()
        )),
    }
}

/// Act on [`resume_check`]'s answer for conversation `id` in `session`.
///
/// What: `Running` is `Ok`. `Unknown` keeps the session and the record and
/// warns on stderr, naming both. `Failed` clears the record and is `Err`,
/// saying whether each step worked; for `init` ([`Pane::Create`]) it first
/// kills the session it created. #9092: a relaunch ([`Pane::Existing`])
/// keeps the session, so its retry hint names `tm fleet relaunch`, which then
/// finds the session and starts a new conversation.
/// Test: `fleet_init_clears_the_conversation_record_when_the_resume_fails`,
/// `fleet_init_keeps_the_resumed_architect_when_its_pane_cannot_be_read`,
/// `fleet_init_says_so_when_the_failed_resume_session_cannot_be_killed`,
/// `fleet_relaunch_keeps_the_session_when_the_resume_fails`.
fn settle_resume(
    check: ResumeCheck,
    root: &Path,
    id: &str,
    session: &str,
    pane: Pane,
) -> anyhow::Result<()> {
    let path = architect_conversation::conversation_path(root);
    let why = match check {
        ResumeCheck::Running => return Ok(()),
        ResumeCheck::Unknown => {
            eprintln!(
                "warning: could not tell whether the resumed `claude` (conversation {id}) runs \
                 in tmux session {session}: tmux or the process table could not be read; kept \
                 the session and the conversation record {}",
                path.display()
            );
            return Ok(());
        }
        ResumeCheck::Failed(why) => why,
    };
    // #8981 critic LOW: a kill that failed must not be reported as done.
    let (killed, next) = match pane {
        // #9092: the relaunched session stays; its idle shell takes the retry.
        Pane::Existing => (format!("kept tmux session {session}"), "tm fleet relaunch"),
        Pane::Create => match kill_session(session) {
            Ok(()) => (format!("killed tmux session {session}"), "tm fleet init"),
            Err(err) => (
                format!(
                    "could NOT kill tmux session {session}; run `tmux kill-session -t \
                     ={session}` ({err})"
                ),
                "tm fleet init",
            ),
        },
    };
    let record = match architect_conversation::clear_conversation(root) {
        Ok(()) => format!(
            "cleared {}, so the next `{next}` starts a new conversation",
            path.display()
        ),
        Err(err) => format!(
            "could NOT clear {} ({err}); remove it, or the next `{next}` resumes {id} again",
            path.display()
        ),
    };
    bail!("resuming the Architect's conversation {id} failed ({why}); {killed}, and {record}")
}

/// Kill tmux session `session`; `Err` says why it may still run.
fn kill_session(session: &str) -> Result<(), String> {
    // #10701: on the fleet's server only.
    let out = run_fleet(&TmuxCommand::KillSession {
        name: session.to_owned(),
    })
    .map_err(|e| format!("cannot run tmux: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!(
        "tmux kill-session failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

/// The arguments the Architect's `claude` line adds for #8981.
///
/// Why: the owner (2026-10-01): "We should not require a remote session" —
/// no `tmux attach` and `/remote-control` after a relaunch.
/// What: the conversation's `--resume <id>` or `--session-id <id>`, then
/// `--remote-control <session>` last. #9025: the Remote Control name is the
/// tmux session name; `send_spec_launch` adds the matching `--name`.
/// Test: `the_architect_line_resumes_and_enables_remote_control`,
/// `fleet_init_names_the_remote_session_after_its_tmux_session`.
pub(crate) fn architect_args(conversation: &ConversationStart, session: &str) -> Vec<String> {
    let mut args = conversation.claude_args().to_vec();
    // #9025: name the Remote Control session after the tmux session.
    args.extend(["--remote-control".to_owned(), session.to_owned()]);
    args
}

/// Bind the Architect identity to the `claude` [`start`] just launched
/// (#8878, ruling A).
///
/// Why: the trust-anchor floor trusts a process record, not the environment,
/// and only this launch path may write one.
/// What: finds the `claude` under the pane shell of the `session`
/// [`start`] created exclusively (one hop through the #2997 disclaim
/// wrapper), so the PID is always a process tm started, never the caller.
/// Then records its PID, start time and `session` under `home`'s
/// `~/.trusty-mpm` ([`architect_session::record_launch`]) and reads the name
/// back. A failure, or a name that reads back as another session (#8878 R1),
/// is `Err`: [`Unbound::NoClaude`] when no `claude` is found, else
/// [`Unbound::NotRecorded`], naming the record path and the OS error (#10448).
/// [`Prepared::send`] makes `NotRecorded` fatal for `init`.
/// Test: `fleet_init_launches_the_architect_and_status_is_complete`,
/// `fleet_init_with_a_session_override_names_every_session`,
/// `fleet_init_fails_and_stops_the_architect_when_its_record_cannot_be_written`.
fn record_process(dir: &Path, home: &Path, session: &str) -> Result<ArmingRecord, Unbound> {
    // #10701: on the fleet's server; no server, no `claude` found.
    let pid = server()
        .ok()
        .and_then(|server| {
            trusty_mpm::core::process::find_claude_pid_in_tmux_on(
                Some(server),
                session,
                20,
                std::time::Duration::from_millis(500),
            )
        })
        .ok_or_else(|| {
            Unbound::NoClaude(format!(
                "no `claude` process appeared in {session} within 10 s"
            ))
        })?;
    record_found(dir, home, session, pid).map_err(Unbound::NotRecorded)
}

/// Record the `claude` at `pid` found in `session` and read its name back.
// #8878: through the one record writer every Architect launch path calls.
fn record_found(dir: &Path, home: &Path, session: &str, pid: u32) -> Result<ArmingRecord, String> {
    // #11821 P3: the configured config dir.
    let root = trusty_mpm::core::config_base::framework_root_under(home);
    architect_session::bind_architect(&root, pid, dir, session)
}

/// Record the stamp on the session, then start `claude` in it from its spec.
fn stamp_and_send(
    profile: &session_profile::SessionProfile,
    claude_spec: &trusty_mpm::runtime::launch_spec::LaunchSpec,
    spec_dir: &Path,
    session: &str,
    root: &Path,
) -> anyhow::Result<()> {
    // #12308: an earlier launch's shim note must not fail this one.
    let clear = run_fleet_argv(&super::shim_record::clear_argv(session))?;
    if !clear.status.success() {
        bail!("failed to clear the launch shim's record note on {session}");
    }
    let (key, value) = session_profile::launch_env(*profile);
    // #10701: on the fleet's server only.
    let set = run_fleet(&TmuxCommand::SetEnvironment {
        session: session.to_owned(),
        key,
        value,
    })?;
    if !set.status.success() {
        bail!("failed to record the launch stamp on {session}");
    }
    // #8308: one call types the short line naming the spec.
    // #10101: the Architect is not a fresh PM; it stays on the default server.
    // #10701: named with `-L`, so an inherited `$TMUX` cannot move it.
    // #8878: unbound here; `record_process` binds through `bind_architect`.
    // #11270: the shim's grant goes under this launch's own `~/.trusty-mpm`.
    trusty_mpm::runtime::cli_launch::send_spec_launch_unbound(
        Some(server()?),
        session,
        claude_spec,
        spec_dir,
        root,
    )
    .map_err(|e| {
        anyhow::anyhow!("{session} was created but `claude` could not be started in it: {e}")
    })
}

/// Fail unless a launch in `dir` resolves to the supervisor profile.
pub(crate) fn require_architect(dir: &Path, session: &str) -> anyhow::Result<()> {
    if session_profile::resolve_ambient(dir).is_architect() {
        return Ok(());
    }
    bail!("{}", pm_refusal(dir, session))
}

/// Why a launch in `dir` would run the PM profile.
fn pm_refusal(dir: &Path, session: &str) -> String {
    let config = trusty_mpm::core::config::MpmConfig::load_default();
    let reason = session_profile::refusal(dir, &config)
        .unwrap_or("the project does not request `profile = \"supervisor\"`");
    format!(
        "not starting {session}: a launch in {} would run the PM profile ({reason})",
        dir.display()
    )
}
