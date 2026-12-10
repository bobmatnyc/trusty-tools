//! Tests for `tm fleet relaunch` (#9092): each contract step and refusal,
//! with tmux, the process table and the launch path stubbed. The full run
//! against a private tmux server is `tests/tm_fleet.rs` (`fleet_relaunch_*`).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use trusty_mpm::core::architect_conversation::ConversationStart;
use trusty_mpm::core::architect_launch::ARCHITECT_RECORDS;
use trusty_mpm::core::content_source::Fetch;
use trusty_mpm::core::process::PaneClaude;
use trusty_mpm::core::project_skill_tier::architect_seed::ArchitectSeed;
use trusty_mpm::core::twin_identity::ArmingRecord;
use trusty_mpm::session_manager::ManagedSessionId;
use trusty_mpm::session_manager::architect_floor::ARCHITECT_ROLE;

use super::super::launch::{Launched, PaneState, Pending, Unbound};
use super::super::session_name::SessionNames;
use super::super::{Probe, Step};
use super::*;
use crate::commands::launch_host::LaunchClaim;

/// The PID the stubbed pane's `claude` has; no such process exists.
const OLD_PID: u32 = 3_999_901;

/// The PID the stubbed restart records.
const NEW_PID: u32 = 3_999_902;

thread_local! {
    static PANE: RefCell<PaneState> = const { RefCell::new(PaneState::Absent) };
    static PANE_CLAUDE: RefCell<VecDeque<PaneClaude>> = const { RefCell::new(VecDeque::new()) };
    static CALLS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// The poller session's pane; `None` answers [`PANE`] for it too.
    static POLL_PANE: RefCell<Option<PaneState>> = const { RefCell::new(None) };
    /// #12878: the scratch checkout [`seeds_of_fixture`] reads; `None` warns nothing.
    static SEED_ROOT: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

/// The relaunch's seed check against [`SEED_ROOT`], never the host content.
fn seeds_of_fixture(_: &Path) -> Vec<Step> {
    match SEED_ROOT.with(|r| r.borrow().clone()) {
        Some(root) => super::super::seed::warnings_of(ArchitectSeed::resolve_in(
            &root,
            None,
            None,
            Fetch::Never,
        )),
        None => Vec::new(),
    }
}

fn pane(name: &str) -> PaneState {
    let poll = POLL_PANE.with(|p| p.borrow().clone());
    match poll {
        Some(state) if name.ends_with("-poll") => state,
        _ => PANE.with(|p| p.borrow().clone()),
    }
}

/// A poller start that runs no script: it logs the session it was asked to
/// start and leaves that session live in `dir`.
fn start_poller(dir: &Path, _: Probe, names: &SessionNames) -> anyhow::Result<()> {
    call(&format!("start-poller {}", names.poll()));
    POLL_PANE.with(|p| *p.borrow_mut() = Some(PaneState::Live(dir.to_path_buf())));
    Ok(())
}

fn no_stamp(_: &str) -> Option<String> {
    None
}

fn old_claude(_: &str) -> Option<u32> {
    Some(OLD_PID)
}

fn architect_ok(_: &Path, _: &str) -> anyhow::Result<()> {
    Ok(())
}

/// The planted answers in order; `Absent` once they run out.
/// The next queued read; #11068: the last one repeats, so a pane queued to
/// end on `Present` keeps a `claude` through the settle wait.
fn pane_claude(_: &str) -> PaneClaude {
    PANE_CLAUDE.with(|q| {
        let mut q = q.borrow_mut();
        if q.len() > 1 {
            q.pop_front()
        } else {
            q.front().copied()
        }
        .unwrap_or(PaneClaude::Absent)
    })
}

fn stop_ok(pid: u32) -> Result<(), String> {
    CALLS.with(|c| c.borrow_mut().push(format!("stop {pid}")));
    Ok(())
}

fn call(name: &str) {
    CALLS.with(|c| c.borrow_mut().push(name.to_owned()));
}

fn one_pane(_: &str) -> Result<usize, String> {
    Ok(1)
}

/// A prepare that succeeds; its send records `NEW_PID`.
fn prepare_bound(dir: &Path, _: &Path, _: &str) -> anyhow::Result<Pending> {
    call("prepare");
    let dir = dir.to_path_buf();
    Ok(Box::new(move || {
        call("send");
        let record = ArmingRecord {
            pid: NEW_PID,
            start_time: 1,
            project_dir: dir,
            armed_at: String::new(),
        };
        Ok((Ok(record), ConversationStart::Resume("c-1".to_owned())))
    }))
}

fn prepare_unbound(_: &Path, _: &Path, _: &str) -> anyhow::Result<Pending> {
    call("prepare");
    Ok(Box::new(|| {
        call("send");
        let launched: Launched = (
            Err(Unbound::NotRecorded(
                "cannot write the Architect launch record /h/x.architect: denied (os error 13)"
                    .to_owned(),
            )),
            ConversationStart::Resume("c-1".to_owned()),
        );
        Ok(launched)
    }))
}

/// #12308: the launch shim could not record `NEW_PID` and stopped it.
fn prepare_shim_stopped(_: &Path, _: &Path, _: &str) -> anyhow::Result<Pending> {
    call("prepare");
    Ok(Box::new(|| {
        call("send");
        let launched: Launched = (
            Err(Unbound::ShimStopped {
                pid: NEW_PID,
                why: "cannot write the Architect launch record /h/x.architect: denied (os error \
                      13)"
                .to_owned(),
            }),
            ConversationStart::Resume("c-1".to_owned()),
        );
        Ok(launched)
    }))
}

/// #12839: no record holds the session name.
fn claim_free(_: &Path, session: &str) -> anyhow::Result<LaunchClaim> {
    call(&format!("claim {session}"));
    Ok(LaunchClaim::Free)
}

/// #12839: a stopped record of `kind` with `id` holds the session name.
fn held(session: &str, id: &str, kind: &str) -> anyhow::Result<LaunchClaim> {
    call(&format!("claim {session}"));
    let holder = serde_json::from_value(serde_json::json!({
        "id": id,
        "name": session,
        "state": "stopped",
        "kind": kind,
    }))
    .expect("summary");
    Ok(LaunchClaim::Resume(Box::new(holder)))
}

/// #12839: the Architect's own stopped record of `dir`, kind `supervisor`.
fn claim_architect(dir: &Path, session: &str) -> anyhow::Result<LaunchClaim> {
    held(session, &architect_id(dir), "supervisor")
}

/// #12839: a stopped `supervisor` record that is not `dir`'s.
fn claim_other_architect(_: &Path, session: &str) -> anyhow::Result<LaunchClaim> {
    held(
        session,
        "26a9f4f4-0000-5000-8000-000000000000",
        "supervisor",
    )
}

/// #12839: a stopped Architect helper record holds the name.
fn claim_helper(_: &Path, session: &str) -> anyhow::Result<LaunchClaim> {
    held(session, "aux-12839", "supervisor_aux")
}

/// #12839: a stopped ordinary record of the directory holds the name.
fn claim_ordinary(_: &Path, session: &str) -> anyhow::Result<LaunchClaim> {
    held(session, "held-12839", "ordinary")
}

/// #12839: the daemon cannot be read.
fn claim_unreadable(_: &Path, session: &str) -> anyhow::Result<LaunchClaim> {
    call(&format!("claim {session}"));
    anyhow::bail!("the tm daemon cannot be reached")
}

/// #12839: a live record holds the name, so the claim refuses.
fn claim_live(_: &Path, session: &str) -> anyhow::Result<LaunchClaim> {
    call(&format!("claim {session}"));
    anyhow::bail!("tmux session name {session} is already held by managed session x (state active)")
}

/// #12839: the name runs on another tmux server.
fn claim_running(_: &Path, session: &str) -> anyhow::Result<LaunchClaim> {
    call(&format!("claim {session}"));
    Ok(LaunchClaim::Running {
        name: session.to_owned(),
        socket: None,
    })
}

/// The Architect record id of `dir`.
fn architect_id(dir: &Path) -> String {
    ManagedSessionId::for_architect(dir, ARCHITECT_ROLE).to_string()
}

/// The daemon's resume route: it refuses a live record of a protected kind
/// with the daemon's own rule and text (`refuse_protected`), else logs the
/// resume; reaches no daemon.
fn resume_daemon(holder: &ManagedSessionSummary) -> anyhow::Result<()> {
    use trusty_mpm::session_manager::architect::{ProtectedVerb, refusal, refuses_verbs};
    use trusty_mpm::session_manager::{ManagedSessionState, SessionKind};
    let kind = holder.kind.unwrap_or(SessionKind::Ordinary);
    let state = ManagedSessionState::from_wire(&holder.state).expect("a known state");
    if refuses_verbs(kind, &state) {
        call(&format!("refused {}", holder.id));
        anyhow::bail!(
            "409: {}",
            refusal(&holder.name, kind, ProtectedVerb::Resume)
        );
    }
    call(&format!("resume {}", holder.id));
    Ok(())
}

/// Creates no session: logs the start and records `NEW_PID`.
fn start_bound(dir: &Path, _: &Path, session: &str) -> anyhow::Result<Launched> {
    call(&format!("start {session}"));
    let record = ArmingRecord {
        pid: NEW_PID,
        start_time: 1,
        project_dir: dir.to_path_buf(),
        armed_at: String::new(),
    };
    Ok((Ok(record), ConversationStart::Resume("c-1".to_owned())))
}

/// #12839: the launch path refuses (a session `init`'s path cannot create).
fn start_fails(_: &Path, _: &Path, session: &str) -> anyhow::Result<Launched> {
    call(&format!("start {session}"));
    anyhow::bail!("tmux refused to create {session}: duplicate session")
}

/// #12839: the session was created but no `claude` was recorded.
fn start_unbound(_: &Path, _: &Path, session: &str) -> anyhow::Result<Launched> {
    call(&format!("start {session}"));
    Ok((
        Err(Unbound::NoClaude(
            "no claude under the pane shell".to_owned(),
        )),
        ConversationStart::Resume("c-1".to_owned()),
    ))
}

const STUB: Ops = Ops {
    probe: Probe {
        pane,
        stamp: no_stamp,
        claude: old_claude,
    },
    architect: architect_ok,
    panes: one_pane,
    pane_claude,
    stop: stop_ok,
    prepare: prepare_bound,
    start_poller,
    claim: claim_free,
    resume: resume_daemon,
    start: start_bound,
    seed_warnings: seeds_of_fixture,
};

/// A scratch home and Architect directory, with the stubs' state planted.
struct Fixture {
    tmp: tempfile::TempDir,
}

impl Fixture {
    fn new(pane: PaneState, pane_claude: &[PaneClaude]) -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(tmp.path().join("arch")).unwrap();
        let fx = Self { tmp };
        // [`live`]'s empty path stands for the fixture's own directory.
        let pane = match pane {
            PaneState::Live(p) if p.as_os_str().is_empty() => PaneState::Live(fx.dir()),
            other => other,
        };
        PANE.with(|p| *p.borrow_mut() = pane);
        PANE_CLAUDE.with(|q| *q.borrow_mut() = pane_claude.iter().copied().collect());
        CALLS.with(|c| c.borrow_mut().clear());
        POLL_PANE.with(|p| *p.borrow_mut() = None);
        fx
    }

    fn dir(&self) -> PathBuf {
        std::fs::canonicalize(self.tmp.path().join("arch")).unwrap()
    }

    fn relaunch(&self, ops: Ops) -> anyhow::Result<RelaunchReport> {
        relaunch(
            &self.dir(),
            self.tmp.path(),
            &SessionNames::default_names(),
            ops,
        )
    }
}

fn calls() -> Vec<String> {
    CALLS.with(|c| c.borrow().clone())
}

fn live() -> PaneState {
    PaneState::Live(PathBuf::new())
}

/// #12839: with no session and no stopped record, relaunch refuses, names
/// `tm fleet init`, and only reads the claim.
#[test]
fn relaunch_refuses_an_absent_session_with_no_record_and_names_init() {
    let fx = Fixture::new(PaneState::Absent, &[]);
    let err = fx.relaunch(STUB).expect_err("an absent session is refused");
    let text = format!("{err:#}");
    assert!(text.contains("no tmux session tm-architect runs"), "{text}");
    assert!(text.contains("tm fleet init --dir"), "{text}");
    assert_eq!(calls(), ["claim tm-architect"]);
}

/// #12839 (ruling D86): with no session, the Architect's own stopped
/// `supervisor` record is started on the launch path `init` uses, never
/// sent to the daemon's resume route (which refuses it), and bound like a
/// live relaunch: the poller, then the registration of that same record.
#[test]
fn relaunch_starts_the_absent_architect_and_registers_it_12839() {
    let fx = Fixture::new(PaneState::Absent, &[]);
    let mut ops = STUB;
    ops.claim = claim_architect;
    let report = fx
        .relaunch(ops)
        .expect("the stopped Architect comes back up");
    assert_eq!(
        calls(),
        [
            "claim tm-architect",
            "start tm-architect",
            "start-poller tm-architect-poll"
        ]
    );
    assert!(!report.failed(), "{}", report.render());
    let reg = report.registration.as_ref().expect("a registration");
    assert_eq!(reg.session, "tm-architect");
    assert_eq!(reg.dir, fx.dir());
    // The daemon upserts the registration under this id: the stopped one.
    assert_eq!(architect_id(&reg.dir), architect_id(&fx.dir()));
    let text = report.render();
    for want in [
        format!(
            "created it for the stopped Architect record {}",
            architect_id(&fx.dir())
        ),
        format!("bound to claude pid {NEW_PID}"),
        "started poller session tm-architect-poll".to_owned(),
    ] {
        assert!(text.contains(&want), "{want}: {text}");
    }
}

/// #12878: content missing a seed skill does not stop a relaunch. The report
/// warns, naming the file and the content origin, and the Architect starts.
#[test]
fn relaunch_warns_on_a_missing_seed_and_still_starts_12878() {
    let checkout = super::super::tests::checkout_without("architect/skills/trusty-tools.md");
    let root = std::fs::canonicalize(checkout.path()).unwrap();
    SEED_ROOT.with(|r| *r.borrow_mut() = Some(root.clone()));
    let fx = Fixture::new(PaneState::Absent, &[]);
    let mut ops = STUB;
    ops.claim = claim_architect;
    let report = fx.relaunch(ops);
    SEED_ROOT.with(|r| *r.borrow_mut() = None);
    let report = report.expect("a missing seed skill does not stop the relaunch");
    let text = report.render();
    assert!(!report.failed(), "{text}");
    assert!(calls().contains(&"start tm-architect".to_owned()), "{text}");
    assert!(
        text.contains("WARNING")
            && text.contains("instructions/architect/skills/trusty-tools.md")
            && text.contains(&root.display().to_string()),
        "{text}"
    );
}

/// #12878: a relaunch reuses the seeded `CLAUDE.md`, so content without the
/// template warns (the seed load's error, naming the file) and still starts.
#[test]
fn relaunch_warns_on_a_missing_template_and_still_starts_12878() {
    let checkout = super::super::tests::checkout_without("architect/templates/CLAUDE.md");
    let root = std::fs::canonicalize(checkout.path()).unwrap();
    SEED_ROOT.with(|r| *r.borrow_mut() = Some(root.clone()));
    let fx = Fixture::new(PaneState::Absent, &[]);
    let mut ops = STUB;
    ops.claim = claim_architect;
    let report = fx.relaunch(ops);
    SEED_ROOT.with(|r| *r.borrow_mut() = None);
    let report = report.expect("a missing template does not stop the relaunch");
    let text = report.render();
    assert!(!report.failed(), "{text}");
    assert!(calls().contains(&"start tm-architect".to_owned()), "{text}");
    assert!(
        text.contains("WARNING")
            && text.contains("instructions/architect/templates/CLAUDE.md")
            && text.contains(&root.display().to_string()),
        "{text}"
    );
}

/// #12839: a stopped record of a kind the daemon resumes still goes through
/// the daemon's resume route (#12845); nothing is started or registered.
#[test]
fn relaunch_resumes_a_stopped_ordinary_record_through_the_daemon_12839() {
    let fx = Fixture::new(PaneState::Absent, &[]);
    let mut ops = STUB;
    ops.claim = claim_ordinary;
    let report = fx.relaunch(ops).expect("a stopped record resumes");
    assert_eq!(calls(), ["claim tm-architect", "resume held-12839"]);
    assert!(!report.failed(), "{}", report.render());
    assert!(report.registration.is_none());
    let text = report.render();
    assert!(
        text.contains("resumed its stopped record held-12839"),
        "{text}"
    );
}

/// #12839: with no session, every claim other than a resumable record of
/// this directory refuses after the claim read alone: nothing is resumed,
/// started, polled or registered.
#[test]
fn relaunch_refuses_every_other_claim_before_any_change_12839() {
    type Claim = fn(&Path, &str) -> anyhow::Result<LaunchClaim>;
    let cases: [(Claim, &str); 6] = [
        (claim_unreadable, "its stopped record cannot be read"),
        (claim_live, "already held by managed session"),
        (claim_running, "other than the fleet's"),
        (claim_other_architect, "is not the record of"),
        (claim_helper, "protected kind ArchitectAux"),
        (claim_free, "tm fleet init --dir"),
    ];
    for (i, (claim, want)) in cases.into_iter().enumerate() {
        let fx = Fixture::new(PaneState::Absent, &[]);
        let mut ops = STUB;
        ops.claim = claim;
        let err = fx.relaunch(ops).expect_err("refused");
        let text = format!("{err:#}");
        assert!(text.contains(want), "case {i}: {text}");
        assert_eq!(calls(), ["claim tm-architect"], "case {i}");
    }
}

/// #12839 fail-open check: the launch path refusing fails the relaunch,
/// with no poller and no registration.
#[test]
fn relaunch_fails_and_registers_nothing_when_the_absent_architect_cannot_start_12839() {
    let fx = Fixture::new(PaneState::Absent, &[]);
    let mut ops = STUB;
    ops.claim = claim_architect;
    ops.start = start_fails;
    let err = fx.relaunch(ops).expect_err("a failed start fails");
    let text = format!("{err:#}");
    assert!(
        text.contains("the Architect was NOT started for its stopped record")
            && text.contains("duplicate session"),
        "{text}"
    );
    assert_eq!(calls(), ["claim tm-architect", "start tm-architect"]);
}

/// #12839 fail-open check: an Architect started with no recorded `claude`
/// is stopped and fails the relaunch, with no poller and no registration.
#[test]
fn relaunch_fails_and_registers_nothing_when_the_absent_architect_is_unbound_12839() {
    let fx = Fixture::new(PaneState::Absent, &[]);
    let mut ops = STUB;
    ops.claim = claim_architect;
    ops.start = start_unbound;
    let err = fx.relaunch(ops).expect_err("an unbound start fails");
    let text = format!("{err:#}");
    assert!(text.contains("is NOT bound"), "{text}");
    assert_eq!(
        calls(),
        [
            "claim tm-architect".to_owned(),
            "start tm-architect".to_owned(),
            format!("stop {OLD_PID}")
        ]
    );
}

/// One refusal case: the pane, the `claude` answers, the PID lookup and the
/// text the error must carry.
type Refusal = (
    PaneState,
    &'static [PaneClaude],
    fn(&str) -> Option<u32>,
    &'static str,
);

#[test]
fn relaunch_refuses_before_any_change_when_the_pane_cannot_be_read() {
    let cases: [Refusal; 5] = [
        (
            PaneState::Unknown("no tmux".to_owned()),
            &[],
            old_claude,
            "cannot read tmux session tm-architect",
        ),
        (PaneState::Dead(PathBuf::new()), &[], old_claude, "is dead"),
        (
            PaneState::Live(PathBuf::from("/elsewhere")),
            &[],
            old_claude,
            "runs in /elsewhere",
        ),
        (
            live(),
            &[PaneClaude::Unknown],
            old_claude,
            "cannot tell whether a `claude`",
        ),
        // A `claude` that is not under the pane shell cannot be stopped.
        (
            live(),
            &[PaneClaude::Present],
            |_| None,
            "not under its shell",
        ),
    ];
    for (i, (pane, answers, claude, want)) in cases.into_iter().enumerate() {
        let fx = Fixture::new(pane, answers);
        let mut ops = STUB;
        ops.probe.claude = claude;
        let err = fx.relaunch(ops).expect_err("refused");
        let text = format!("{err:#}");
        assert!(text.contains(want), "case {i}: {text}");
        assert!(calls().is_empty(), "case {i}: {:?}", calls());
    }
}

#[test]
fn relaunch_refuses_a_directory_that_is_not_an_architect() {
    let fx = Fixture::new(live(), &[PaneClaude::Present]);
    let mut ops = STUB;
    ops.architect = |_, _| anyhow::bail!("a launch would run the PM profile");
    let err = fx.relaunch(ops).expect_err("a PM directory is refused");
    assert!(format!("{err:#}").contains("PM profile"), "{err:#}");
    assert!(calls().is_empty(), "{:?}", calls());
}

#[test]
fn relaunch_stops_the_old_claude_before_the_new_one_starts() {
    let fx = Fixture::new(live(), &[PaneClaude::Present, PaneClaude::Absent]);
    let report = fx.relaunch(STUB).expect("relaunched");
    assert_eq!(
        calls(),
        [
            "prepare".to_owned(),
            format!("stop {OLD_PID}"),
            "send".to_owned()
        ]
    );
    assert!(!report.failed(), "{}", report.render());
    let text = report.render();
    assert!(
        text.contains(&format!(
            "stopped the unbound `claude` pid {OLD_PID} in tmux session tm-architect"
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!("bound to claude pid {NEW_PID}")),
        "{text}"
    );
    assert!(text.contains("resuming conversation c-1"), "{text}");
    let reg = report
        .registration
        .expect("a bound Architect is registered");
    assert_eq!(reg.session, "tm-architect");
    assert_eq!(reg.dir, fx.dir());
}

#[test]
fn relaunch_starts_a_claude_when_none_ran() {
    let fx = Fixture::new(live(), &[PaneClaude::Absent]);
    let report = fx.relaunch(STUB).expect("relaunched");
    assert_eq!(calls(), ["prepare".to_owned(), "send".to_owned()]);
    assert!(matches!(&report.steps[0], Step::Unchanged(t) if t.contains("no `claude` ran")));
}

/// #10357: after a reboot the poller is gone; a bound relaunch starts it,
/// and only it, once. A second run finds it running and starts nothing; a
/// poller session in another directory is a FAILED step, never a second one.
#[test]
fn relaunch_restores_a_missing_poller_once() {
    let fx = Fixture::new(live(), &[PaneClaude::Absent]);
    POLL_PANE.with(|p| *p.borrow_mut() = Some(PaneState::Absent));
    let first = fx.relaunch(STUB).expect("relaunched");
    assert!(!first.failed(), "{}", first.render());
    assert!(
        first
            .render()
            .contains("started poller session tm-architect-poll"),
        "{}",
        first.render()
    );
    let second = fx.relaunch(STUB).expect("relaunched again");
    assert!(
        second
            .render()
            .contains("poller session tm-architect-poll is running"),
        "{}",
        second.render()
    );
    let starts: Vec<String> = calls()
        .into_iter()
        .filter(|c| c.starts_with("start-poller"))
        .collect();
    assert_eq!(starts, ["start-poller tm-architect-poll"], "{:?}", calls());
    let reg = second.registration.expect("registered");
    assert_eq!(reg.poll_session.as_deref(), Some("tm-architect-poll"));

    let fx = Fixture::new(live(), &[PaneClaude::Absent]);
    POLL_PANE.with(|p| *p.borrow_mut() = Some(PaneState::Live("/elsewhere".into())));
    let report = fx.relaunch(STUB).expect("relaunched");
    assert!(report.failed(), "{}", report.render());
    assert!(report.render().contains("already runs in /elsewhere"));
    assert!(!calls().iter().any(|c| c.starts_with("start-poller")));
}

/// #10357 fail closed: an unreadable or non-Architect setup, and a new
/// `claude` that is not recorded, start no poller, and the error says why.
#[test]
fn relaunch_never_starts_a_poller_unless_the_architect_is_bound() {
    let fx = Fixture::new(live(), &[PaneClaude::Absent]);
    POLL_PANE.with(|p| *p.borrow_mut() = Some(PaneState::Absent));
    let mut ops = STUB;
    ops.architect = |_, _| anyhow::bail!("cannot read ~/.trusty-mpm/config.toml"); // path-literal: allow (display text)
    let err = fx.relaunch(ops).expect_err("an unreadable config refuses");
    assert!(format!("{err:#}").contains("cannot read"), "{err:#}");
    assert!(calls().is_empty(), "{:?}", calls());

    let fx = Fixture::new(live(), &[PaneClaude::Absent]);
    POLL_PANE.with(|p| *p.borrow_mut() = Some(PaneState::Absent));
    let mut ops = STUB;
    ops.prepare = prepare_unbound;
    ops.probe.claude = |_| Some(NEW_PID);
    let err = fx.relaunch(ops).expect_err("an unrecorded claude fails");
    assert!(format!("{err:#}").contains("is NOT bound"), "{err:#}");
    assert!(
        !calls().iter().any(|c| c.starts_with("start-poller")),
        "{:?}",
        calls()
    );
}

#[test]
fn relaunch_refuses_a_session_with_more_than_one_pane() {
    // #9092 critic HIGH: a split or a second window makes the active pane
    // another than the Architect's, so nothing may be read, stopped or typed.
    let fx = Fixture::new(live(), &[PaneClaude::Present]);
    let mut ops = STUB;
    ops.panes = |_| Ok(2);
    let err = fx.relaunch(ops).expect_err("two panes are refused");
    assert!(format!("{err:#}").contains("has 2 panes"), "{err:#}");
    assert!(calls().is_empty(), "{:?}", calls());

    let fx = Fixture::new(live(), &[PaneClaude::Present]);
    ops.panes = |_| Err("no server".to_owned());
    let err = fx
        .relaunch(ops)
        .expect_err("an uncounted session is refused");
    assert!(
        format!("{err:#}").contains("cannot count the panes"),
        "{err:#}"
    );
    assert!(calls().is_empty(), "{:?}", calls());
}

#[test]
fn relaunch_stops_nothing_when_the_launch_cannot_be_prepared() {
    // #9092 critic HIGH: every launch-path refusal precedes the stop.
    let fx = Fixture::new(live(), &[PaneClaude::Present, PaneClaude::Absent]);
    let mut ops = STUB;
    ops.prepare = |_, _, _| {
        call("prepare");
        anyhow::bail!("cannot compose the PM instructions")
    };
    let err = fx.relaunch(ops).expect_err("a failed prepare refuses");
    let text = format!("{err:#}");
    assert!(text.contains("nothing was stopped"), "{text}");
    assert!(
        text.contains("cannot compose the PM instructions"),
        "{text}"
    );
    assert_eq!(calls(), ["prepare".to_owned()], "no stop, no send");
}

#[test]
fn relaunch_names_the_stopped_pid_when_the_new_claude_fails() {
    let fx = Fixture::new(live(), &[PaneClaude::Present, PaneClaude::Absent]);
    let mut ops = STUB;
    ops.prepare = |_, _, _| {
        call("prepare");
        Ok(Box::new(|| -> anyhow::Result<Launched> {
            call("send");
            anyhow::bail!("tmux refused the keys")
        }))
    };
    let err = fx.relaunch(ops).expect_err("a failed send is an error");
    let text = format!("{err:#}");
    assert!(
        text.contains(&format!(
            "stopped claude pid {OLD_PID} in tmux session tm-architect"
        )),
        "{text}"
    );
    assert!(text.contains("tmux refused the keys"), "{text}");
    assert_eq!(
        calls(),
        [
            "prepare".to_owned(),
            format!("stop {OLD_PID}"),
            "send".to_owned()
        ]
    );

    // A second pane appearing after the stop also names the stopped PID.
    let fx = Fixture::new(live(), &[PaneClaude::Present, PaneClaude::Absent]);
    ops.prepare = prepare_bound;
    ops.panes = |_| {
        let stopped = CALLS.with(|c| c.borrow().iter().any(|n| n.starts_with("stop")));
        Ok(if stopped { 2 } else { 1 })
    };
    let err = fx
        .relaunch(ops)
        .expect_err("a split after the stop is refused");
    let text = format!("{err:#}");
    assert!(
        text.contains(&format!("stopped claude pid {OLD_PID}")),
        "{text}"
    );
    assert!(!calls().contains(&"send".to_owned()), "{:?}", calls());
}

/// #11068: a pane that still reads `Present` once after the stop, then
/// `Absent`, is a relaunch, not a refusal.
#[test]
fn relaunch_waits_for_the_pane_to_settle_after_the_stop() {
    let reads = [PaneClaude::Present, PaneClaude::Present, PaneClaude::Absent];
    let fx = Fixture::new(live(), &reads);
    let report = fx.relaunch(STUB).expect("the pane settles");
    assert!(!report.failed(), "{}", report.render());
    assert_eq!(
        calls(),
        [
            "prepare".to_owned(),
            format!("stop {OLD_PID}"),
            "send".to_owned()
        ]
    );
}

/// A pane that keeps a `claude` through the whole settle wait still refuses
/// (#9092); #11068: the wait is bounded by [`PANE_SETTLE`].
#[test]
fn relaunch_never_types_into_a_pane_that_still_holds_a_claude() {
    let started = std::time::Instant::now();
    let fx = Fixture::new(live(), &[PaneClaude::Present, PaneClaude::Present]);
    let err = fx.relaunch(STUB).expect_err("a surviving claude refuses");
    assert!(
        format!("{err:#}").contains("still holds a `claude`"),
        "{err:#}"
    );
    assert_eq!(
        calls(),
        ["prepare".to_owned(), format!("stop {OLD_PID}")],
        "no send"
    );
    let waited = started.elapsed();
    assert!(
        waited >= PANE_SETTLE,
        "refused before the bound: {waited:?}"
    );
    assert!(
        waited < PANE_SETTLE * 2,
        "waited past the bound: {waited:?}"
    );

    let fx = Fixture::new(live(), &[PaneClaude::Present]);
    let mut ops = STUB;
    ops.stop = |_| Err("permission denied".to_owned());
    let err = fx.relaunch(ops).expect_err("a failed stop refuses");
    assert!(
        format!("{err:#}").contains("could not stop claude pid"),
        "{err:#}"
    );
    assert_eq!(calls(), ["prepare".to_owned()], "no send");
}

/// #10448 Fail-Open Check: a new `claude` whose record did not land is
/// stopped, and the run is an error naming the record and the stop; it was a
/// FAILED step that left the unbound `claude` running.
#[test]
fn relaunch_stops_an_unrecorded_claude_and_fails() {
    let fx = Fixture::new(live(), &[PaneClaude::Absent]);
    let mut ops = STUB;
    ops.prepare = prepare_unbound;
    ops.probe.claude = |_| Some(NEW_PID);
    let err = fx
        .relaunch(ops)
        .expect_err("an unrecorded claude fails the run");
    let text = format!("{err:#}");
    assert!(text.contains("is NOT bound"), "{text}");
    assert!(
        text.contains("/h/x.architect: denied (os error 13)"),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "stopped claude pid {NEW_PID}, so no Architect runs unbound"
        )),
        "{text}"
    );
    assert_eq!(
        calls(),
        [
            "prepare".to_owned(),
            "send".to_owned(),
            format!("stop {NEW_PID}")
        ]
    );

    // A stop that fails says the `claude` may still run, and how to stop it.
    let fx = Fixture::new(live(), &[PaneClaude::Absent]);
    ops.stop = |_| Err("permission denied".to_owned());
    let text = format!("{:#}", fx.relaunch(ops).expect_err("still an error"));
    assert!(
        text.contains(&format!("could NOT stop claude pid {NEW_PID}")),
        "{text}"
    );
    assert!(
        text.contains("tmux kill-session -t =tm-architect"),
        "{text}"
    );
}

/// #12308: a `claude` the launch shim stopped is exit 1 naming the shim's
/// pid, once the pane proves empty; a pane that still shows a `claude` gets
/// the #10448 stop.
#[test]
fn relaunch_reports_the_shims_stop_and_fails_12308() {
    let fx = Fixture::new(live(), &[PaneClaude::Absent]);
    let mut ops = STUB;
    ops.prepare = prepare_shim_stopped;
    ops.probe.claude = |_| Some(NEW_PID);
    let text = format!("{:#}", fx.relaunch(ops).expect_err("a shim stop fails"));
    assert!(text.contains("is NOT bound"), "{text}");
    assert!(text.contains("denied (os error 13)"), "{text}");
    assert!(
        text.contains(&format!(
            "shim stopped claude pid {NEW_PID}, so no Architect runs unbound"
        )),
        "{text}"
    );
    assert_eq!(calls(), ["prepare", "send"]);

    let fx = Fixture::new(live(), &[PaneClaude::Absent, PaneClaude::Present]);
    let text = format!("{:#}", fx.relaunch(ops).expect_err("still an error"));
    assert!(text.contains("but a `claude` may still run"), "{text}");
    assert!(
        calls().contains(&format!("stop {NEW_PID}")),
        "{:?}",
        calls()
    );
}

/// Write the `<pid>.architect` record (when `project` is set) and the
/// sidecar naming `session` under `root`.
fn plant(root: &Path, pid: u32, session: &str, project: Option<&Path>) {
    if let Some(project) = project {
        let record = ArmingRecord {
            pid,
            start_time: 50,
            project_dir: project.to_path_buf(),
            armed_at: String::new(),
        };
        ARCHITECT_RECORDS.write(root, &record).expect("record");
    }
    std::fs::write(
        root.join(format!("architect-launch/{pid}.architect-session")),
        format!(r#"{{"pid": {pid}, "start_time": 50, "session": "{session}"}}"#),
    )
    .expect("sidecar");
}

#[test]
fn prune_replaced_removes_only_this_sessions_dead_records() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join(".trusty-mpm");
    std::fs::create_dir_all(root.join("architect-launch")).unwrap();
    let dir = std::fs::canonicalize(tmp.path()).unwrap();
    let other = tmp.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    plant(&root, 100, "tm-architect", Some(&dir)); // dead: removed
    plant(&root, 101, "tm-architect", Some(&dir)); // alive: kept
    plant(&root, 102, "tm-architect", Some(&other)); // other project: kept
    plant(&root, 103, "tm-other", Some(&dir)); // other session: kept
    plant(&root, 104, "tm-architect", Some(&dir)); // PID reused: removed
    plant(&root, 105, "tm-architect", Some(&dir)); // cannot tell: kept
    plant(&root, 106, "tm-architect", None); // orphan sidecar, dead: removed
    plant(&root, NEW_PID, "tm-architect", Some(&dir)); // the new launch: kept
    let start_time = |pid: u32| match pid {
        101 => Ok(Some(50)),
        104 => Ok(Some(51)),
        105 => Err("ps failed".to_owned()),
        _ => Ok(None),
    };

    let step = prune_replaced(&root, &dir, "tm-architect", NEW_PID, &start_time);

    let Some(Step::Changed(text)) = step else {
        panic!("expected a removal, got {step:?}");
    };
    for pid in [100, 104, 106] {
        assert!(text.contains(&pid.to_string()), "{text}");
        assert!(!ARCHITECT_RECORDS.path(&root, pid).exists(), "record {pid}");
        let sidecar = root.join(format!("architect-launch/{pid}.architect-session"));
        assert!(!sidecar.exists(), "sidecar {pid}");
    }
    for pid in [101, 102, 103, 105, NEW_PID] {
        assert!(ARCHITECT_RECORDS.path(&root, pid).exists(), "record {pid}");
        let sidecar = root.join(format!("architect-launch/{pid}.architect-session"));
        assert!(sidecar.exists(), "sidecar {pid}");
    }
    // Nothing left to remove: no step.
    assert_eq!(
        prune_replaced(&root, &dir, "tm-architect", NEW_PID, &start_time),
        None
    );
}

// #11061: the fake `claude` process, shared with `tests/tm_fleet.rs`.
#[path = "../../../../../tests/common/fake_claude.rs"]
mod fake_claude;

/// Spawn `command`, reaped by a thread so a stopped child does not linger as
/// a zombie, and panic if it is not still running a moment later.
///
/// #10089: on a host whose `sleep` is a multicall binary (uutils coreutils on
/// EVO) a program name it does not know exits at once; without this check the
/// test then fails with "the process table holds no entry for pid N".
fn spawn_alive(mut command: std::process::Command) -> u32 {
    let mut child = command.spawn().expect("spawn");
    let pid = child.id();
    std::thread::sleep(Duration::from_millis(300));
    if let Ok(Some(status)) = child.try_wait() {
        panic!("sleeper pid {pid} ({command:?}) exited at once: {status}");
    }
    std::thread::spawn(move || child.wait());
    pid
}

/// Spawn the fake `claude` (see [`fake_claude`]) in `bin` for 600 s.
fn spawn_sleeper(bin: &Path) -> u32 {
    let mut command = std::process::Command::new(fake_claude::sleeper(bin));
    command
        .args(fake_claude::argv())
        .env(fake_claude::SECS_ENV, "600");
    spawn_alive(command)
}

#[test]
fn stop_claude_ends_a_claude_process() {
    let bin = tempfile::tempdir().expect("tempdir");
    let pid = spawn_sleeper(bin.path());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !process::process_name_is_claude(pid) && Instant::now() < deadline {
        std::thread::sleep(STOP_POLL);
    }
    stop_claude(pid).expect("stopped");
    assert!(
        process_facts(pid).is_err() || !process::process_name_is_claude(pid),
        "pid {pid} still runs"
    );
}

#[test]
fn stop_claude_refuses_a_process_not_named_claude() {
    // #10089: the real `sleep`, unrenamed; a symlink with an unknown name dies
    // under a multicall `sleep`. Its process name is `sleep`, not `claude`.
    let mut sleep = std::process::Command::new("/bin/sleep");
    sleep.arg("600");
    let pid = spawn_alive(sleep);
    let err = stop_claude(pid).expect_err("not a claude");
    assert!(err.contains("is not a `claude` process"), "{err}");
    assert!(process::is_process_alive(pid), "the process was signalled");
    let _ = std::process::Command::new("kill")
        .arg(pid.to_string())
        .status();
}

#[test]
fn stop_claude_refuses_an_ancestor_of_this_process() {
    // #9092 critic MEDIUM: run from inside the Architect, the pane's `claude`
    // is an ancestor of `tm`; stopping it would kill the caller.
    let me = std::process::id();
    let parent = process_facts(me)
        .ok()
        .and_then(|f| f.parent)
        .expect("the test process has a parent");
    for pid in [me, parent] {
        let err = stop_claude(pid).expect_err("an ancestor is refused");
        assert!(err.contains("runs this `tm`"), "{err}");
        assert!(err.contains("operator terminal"), "{err}");
        assert!(process::is_process_alive(pid), "pid {pid} was signalled");
    }
}
