//! `tm fleet relaunch` with no tmux session: bring the stopped record back up (#12839).
//!
//! Why: after a reboot no `tm-architect` session runs and the Architect's
//! managed record is `Stopped`. Owner ruling D86 has relaunch bring it up.
//! The daemon's resume route refuses every live record of a protected kind
//! (`session_manager::architect::refuse_protected`), and `Stopped` is not
//! terminal, so the Architect's own record cannot go through it.
//! What: [`resume_absent`] reads the name claim. The Architect's own record
//! ([`ManagedSessionId::for_architect`], kind `supervisor`) is started on the
//! launch path `init` uses and bound by [`super::bind_new`], so its
//! registration upserts that same record id. A stopped record of a kind the
//! daemon resumes goes through the daemon's resume route ([`resume_held`]).
//! Every other answer refuses before any change. [`relaunch_printed`] is the
//! whole CLI run, shared by `tm fleet relaunch` and a plain `tm` that meets
//! the stopped Architect record ([`resume_architect`]).
//! Test: `relaunch_tests.rs` (`*_12839`); `tests/tm_fleet.rs`
//! (`fleet_relaunch_starts_a_stopped_architect_and_registers_its_record_12839`).

use std::future::Future;
use std::path::Path;
use std::pin::Pin;

use anyhow::{Context, anyhow, bail};
use trusty_mpm::client::ManagedSessionSummary;
use trusty_mpm::session_manager::architect_floor::ARCHITECT_ROLE;
use trusty_mpm::session_manager::{ManagedSessionId, SessionKind};

use super::super::session_name::{self, SessionNames};
use super::super::{Step, inside_claude, register};
use super::{LIVE, LaunchClaim, Ops, RelaunchReport, bind_new, launch, relaunch};

/// Bring up the stopped record that holds the Architect's session name in
/// `dir`, or refuse (#12839).
///
/// Why: see the module doc.
/// What: `ops.claim` reads which record holds the name; an unreadable daemon
/// or a live holder is its `Err`, and refuses. A `supervisor` record must be
/// [`ManagedSessionId::for_architect`] of `dir`; then `ops.start` creates the
/// session and starts and records its `claude`, and [`bind_new`] adds the
/// poller, the prune and the registration. A record of another protected
/// kind refuses. Any other stopped record is resumed by `ops.resume`, with
/// no registration. No record, or a session on another tmux server, refuses
/// naming `tm fleet init`.
/// Test: `relaunch_starts_the_absent_architect_and_registers_it_12839`,
/// `relaunch_resumes_a_stopped_ordinary_record_through_the_daemon_12839`,
/// `relaunch_refuses_every_other_claim_before_any_change_12839`,
/// `relaunch_fails_and_registers_nothing_when_the_absent_architect_cannot_start_12839`,
/// `relaunch_fails_and_registers_nothing_when_the_absent_architect_is_unbound_12839`,
/// `relaunch_refuses_an_absent_session_with_no_record_and_names_init`.
pub(super) fn resume_absent(
    dir: &Path,
    home: &Path,
    names: &SessionNames,
    ops: Ops,
) -> anyhow::Result<RelaunchReport> {
    let session = names.architect();
    let init = format!("start it with `tm fleet init --dir {}`", dir.display());
    let claim = (ops.claim)(dir, session).with_context(|| {
        format!("no tmux session {session} runs and its stopped record cannot be read; {init}")
    })?;
    let holder = match claim {
        LaunchClaim::Resume(holder) => holder,
        LaunchClaim::Free => bail!(
            "no tmux session {session} runs and no stopped record in {} holds that name, so \
             there is no Architect to relaunch; {init}",
            dir.display()
        ),
        LaunchClaim::Running { .. } => bail!(
            "tmux session {session} runs on a tmux server other than the fleet's; not \
             relaunching it"
        ),
    };
    let state = holder.persisted_state.as_deref().unwrap_or(&holder.state);
    let label = format!("{} ({state})", holder.id);
    match holder.kind {
        // #12839: D86 — the daemon refuses this kind; start it as `init` does.
        Some(SessionKind::Architect) => start_architect(dir, home, names, ops, &holder.id, &label),
        Some(kind) if kind.is_protected() => bail!(
            "the stopped record {label} holding tmux session name {session} is of protected kind \
             {kind:?}, not the Architect's; nothing was changed"
        ),
        _ => {
            (ops.resume)(&holder).with_context(|| {
                format!("cannot resume record {label} of tmux session {session}")
            })?;
            Ok(RelaunchReport {
                steps: vec![Step::Changed(format!(
                    "no tmux session {session} ran; resumed its stopped record {label}"
                ))],
                session: session.to_owned(),
                registration: None,
            })
        }
    }
}

/// Start the Architect for its own stopped record `id` (#12839).
///
/// What: refuses a `supervisor` record that is not
/// [`ManagedSessionId::for_architect`] of `dir`; otherwise `ops.start`, then
/// [`bind_new`]. Each failure names the record and is `Err`.
fn start_architect(
    dir: &Path,
    home: &Path,
    names: &SessionNames,
    ops: Ops,
    id: &str,
    label: &str,
) -> anyhow::Result<RelaunchReport> {
    let session = names.architect();
    let own = ManagedSessionId::for_architect(dir, ARCHITECT_ROLE).to_string();
    if id != own {
        bail!(
            "the stopped Architect record {label} holding tmux session name {session} is not the \
             record of {} ({own}); nothing was changed",
            dir.display()
        );
    }
    let failed = || format!("the Architect was NOT started for its stopped record {label}");
    let launched = (ops.start)(dir, home, session).with_context(failed)?;
    let steps = vec![Step::Changed(format!(
        "no tmux session {session} ran; created it for the stopped Architect record {label}"
    ))];
    bind_new(dir, home, names, ops, steps, launched).with_context(failed)
}

/// The whole `tm fleet relaunch` run, printed; exit 1 on a failed step.
///
/// Why: #12839 — a plain `tm` that meets the stopped Architect record must
/// do what `tm fleet relaunch` does, through one path.
/// What: refuses inside a Claude Code session (#10033); the names are
/// `session`, else the recorded ones (#9092); runs [`relaunch`] on
/// `ops` ([`LIVE`], or [`super::AFTER_LOSS`] for the daemon, #14511), sends its
/// registration ([`register::register`]) and prints the report.
/// Test: `fleet_relaunch_starts_a_stopped_architect_and_registers_its_record_12839`,
/// `fleet_relaunch_restarts_the_architect_and_rebinds_it`.
pub(crate) async fn relaunch_printed(
    home: &Path,
    dir: Option<&str>,
    session: Option<&str>,
    ops: Ops,
) -> anyhow::Result<()> {
    // #10033: refuse inside a Claude Code session before anything is read,
    // so a bypass of the pm-guard's text floor cannot relaunch.
    inside_claude::refuse_inside_claude_code(|name| std::env::var_os(name))?;
    // #9092: the flag, else the recorded name; an unreadable one refuses.
    let names = match session {
        Some(name) => SessionNames::new(name)?,
        None => session_name::recorded_names(home).map_err(anyhow::Error::msg)?,
    };
    let dir = super::super::resolve_dir(dir, home)?;
    let mut report = relaunch(&dir, home, &names, ops)?;
    if let Some(reg) = report.registration.take() {
        report.steps.push(register::register(&reg).await);
    }
    print!("{}", report.render());
    // #13045: the error names the first FAILED step, for a reader of stderr only.
    super::super::failed_verdict("relaunch", &report.steps)
}

/// What `settle_claim` awaits to bring up a stopped Architect record.
pub(crate) type ArchitectFuture = Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send>>;

/// [`relaunch_printed`] for directory `dir` and session `session`, under
/// this user's home (#12839).
pub(crate) fn resume_architect(dir: String, session: String) -> ArchitectFuture {
    Box::pin(async move {
        let home = dirs::home_dir().context("cannot resolve the home directory")?;
        relaunch_printed(&home, Some(&dir), Some(&session), LIVE).await
    })
}

/// [`launch::start`] for the daemon's run after a lost tmux server (#14511).
///
/// Why: nobody asked for this launch, so it must not start a second
/// Architect, and its failure must not cost the saved conversation, which
/// [`launch::start`] clears when a resume fails.
/// What: refuses while a launch record names a live Architect `claude`, on
/// any tmux server, or does not read. When no bound `claude` came up it puts
/// the conversation record back as it was.
/// Test: `a_failed_architect_restart_keeps_the_conversation_14511`.
pub(super) fn start_after_loss(
    dir: &Path,
    home: &Path,
    session: &str,
) -> anyhow::Result<launch::Launched> {
    let root = trusty_mpm::core::config_base::framework_root_under(home);
    let live = trusty_mpm::core::architect_launch::live_architect_lineage(&root)
        .map_err(|why| anyhow!("the launch records could not be read: {why}"))?;
    if let Some(pid) = live.first() {
        bail!("an Architect `claude` (pid {pid}) still runs");
    }
    let path = trusty_mpm::core::architect_conversation::conversation_path(&root);
    // The copy keeps the record's private file mode; only `*.architect` is read there.
    let kept = path.with_extension("architect-conversation-kept");
    match std::fs::copy(&path, &kept) {
        Ok(_) => {}
        // Nothing to lose.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return launch::start(dir, home, session);
        }
        Err(e) => bail!(
            "the saved conversation {} cannot be kept: {e}",
            path.display()
        ),
    }
    let launched = launch::start(dir, home, session);
    if matches!(&launched, Ok((Ok(_), _))) {
        // A copy left behind is overwritten by the next run.
        let _ = std::fs::remove_file(&kept);
        return launched;
    }
    std::fs::rename(&kept, &path)
        .with_context(|| format!("the saved conversation is still in {}", kept.display()))?;
    launched.context("the saved conversation was put back, so `tm fleet relaunch` resumes it")
}

/// [`trusty_mpm::client::DaemonClient::claim_launch_name`] on the daemon (#12839).
pub(super) fn claim_name(dir: &Path, session: &str) -> anyhow::Result<LaunchClaim> {
    on_own_runtime(|| async {
        let daemon = trusty_mpm::client::DaemonClient::from_resolved_socket()?;
        daemon.claim_launch_name(session, dir).await
    })
}

/// Resume `holder` through the daemon's resume route, the one `tm session
/// resume` and `settle_claim` use (#12839).
pub(super) fn resume_held(holder: &ManagedSessionSummary) -> anyhow::Result<()> {
    on_own_runtime(|| async {
        let daemon = trusty_mpm::client::DaemonClient::from_resolved_socket()?;
        crate::commands::guided_resume::restart_via_daemon(&daemon, holder)
            .await
            .map(drop)
    })
}

/// Run an async daemon call from this synchronous path on a runtime of its
/// own thread, so it neither nests nor needs the caller's runtime flavour.
fn on_own_runtime<T, F>(make: impl FnOnce() -> F + Send) -> anyhow::Result<T>
where
    T: Send,
    F: Future<Output = anyhow::Result<T>>,
{
    std::thread::scope(|s| {
        s.spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(make())
        })
        .join()
        .map_err(|_| anyhow!("the daemon call panicked"))?
    })
}
