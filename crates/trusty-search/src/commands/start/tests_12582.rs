//! #12582: after the swap-back to ort, the graceful python embedder re-arms.
//!
//! Why: once the python supervisor gave up, the swap-back watchdog latched
//! `FellBackToOrt` and nothing tried python again for the daemon's lifetime.
//! What: drives `drive_python_lifecycle` with the fakes from `start/tests.rs`
//! under paused tokio time: python serves, dies, ort takes over, then the
//! re-arm either brings python back or fails and waits at the bounded backoff.
//! A child of `tests` so it can reuse that module's private fakes.
//! Test: the tests below.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use super::super::graceful_bootstrap::{
    background_retry_delay, PythonAdapterTeardown, PythonBootstrap, VenvCheck,
};
use super::super::python_rearm::drive_python_lifecycle;
use super::super::swap_back_watchdog::SwapBackOps;
use super::*;

/// Virtual-time bound on any one wait; past it the condition never held.
const WAIT_BOUND: Duration = Duration::from_secs(4 * 3600);

/// The watchdog poll interval the tests drive.
const POLL: Duration = Duration::from_millis(5);

/// A python bootstrap whose adapters pass or fail their probe in a scripted
/// order, each with its own death flag, recording when each was built.
struct RearmBootstrap {
    /// `true` = the next adapter's probe passes. Empty = pass.
    probes: Mutex<VecDeque<bool>>,
    /// `true` = the next launcher lookup succeeds; `false` is a permanent
    /// failure. Empty = succeed.
    launchers: Mutex<VecDeque<bool>>,
    /// One death flag per built adapter, in build order.
    deaths: Mutex<Vec<OrchestratorArc<AtomicBool>>>,
    /// Virtual time of each `build_adapter` call.
    built_at: Mutex<Vec<tokio::time::Instant>>,
    teardowns: OrchestratorArc<AtomicUsize>,
}

impl RearmBootstrap {
    fn scripted(probes: &[bool]) -> OrchestratorArc<Self> {
        Self::scripted_with_launchers(probes, &[])
    }

    fn scripted_with_launchers(probes: &[bool], launchers: &[bool]) -> OrchestratorArc<Self> {
        OrchestratorArc::new(Self {
            probes: Mutex::new(probes.iter().copied().collect()),
            launchers: Mutex::new(launchers.iter().copied().collect()),
            deaths: Mutex::new(Vec::new()),
            built_at: Mutex::new(Vec::new()),
            teardowns: OrchestratorArc::new(AtomicUsize::new(0)),
        })
    }

    /// Confirm the death of the adapter built `n`th (0-based).
    fn kill(&self, n: usize) {
        let deaths = self.deaths.lock().expect("deaths lock");
        deaths[n].store(true, Ordering::Release);
    }

    fn built(&self) -> Vec<tokio::time::Instant> {
        self.built_at.lock().expect("built_at lock").clone()
    }

    fn torn_down(&self) -> usize {
        self.teardowns.load(Ordering::SeqCst)
    }
}

impl PythonBootstrap for RearmBootstrap {
    fn ensure_venv(&self, _check: VenvCheck) -> anyhow::Result<()> {
        Ok(())
    }

    fn locate_launcher(&self) -> anyhow::Result<std::path::PathBuf> {
        let found = self
            .launchers
            .lock()
            .expect("launchers lock")
            .pop_front()
            .unwrap_or(true);
        if !found {
            anyhow::bail!("fake launcher missing");
        }
        Ok(std::path::PathBuf::from("/fake/trusty-embedderd-py"))
    }

    fn build_adapter(
        &self,
        _launcher: std::path::PathBuf,
        _startup_budget: Duration,
    ) -> (
        OrchestratorArc<dyn crate::core::Embedder>,
        Option<OrchestratorArc<OrchestratorAtomicU32>>,
        OrchestratorArc<dyn PythonAdapterTeardown>,
    ) {
        self.built_at
            .lock()
            .expect("built_at lock")
            .push(tokio::time::Instant::now());
        let passes = self
            .probes
            .lock()
            .expect("probes lock")
            .pop_front()
            .unwrap_or(true);
        let adapter: OrchestratorArc<dyn crate::core::Embedder> = if passes {
            OrchestratorArc::new(FakePythonEmbedderOk)
        } else {
            OrchestratorArc::new(FakePythonEmbedderErr)
        };
        let terminated = OrchestratorArc::new(AtomicBool::new(false));
        self.deaths
            .lock()
            .expect("deaths lock")
            .push(OrchestratorArc::clone(&terminated));
        let teardown: OrchestratorArc<dyn PythonAdapterTeardown> =
            OrchestratorArc::new(FakeTeardown {
                calls: OrchestratorArc::clone(&self.teardowns),
                terminated,
            });
        (
            adapter,
            Some(OrchestratorArc::new(OrchestratorAtomicU32::new(4242))),
            teardown,
        )
    }

    fn probe_timeout(&self) -> Duration {
        Duration::from_secs(5)
    }
}

/// Advance virtual time until `cond` holds; `false` past [`WAIT_BOUND`].
async fn wait_until(cond: impl Fn() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + WAIT_BOUND;
    while tokio::time::Instant::now() < deadline {
        if cond() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    cond()
}

/// A switchable on ort mid-bootstrap, the lifecycle task attached to it, and
/// the fakes driving it.
fn start_lifecycle(
    probes: &[bool],
) -> (
    OrchestratorArc<SwitchableEmbedder>,
    SearchAppState,
    OrchestratorArc<RearmBootstrap>,
    OrchestratorArc<AtomicUsize>,
) {
    start_lifecycle_with(RearmBootstrap::scripted(probes))
}

/// [`start_lifecycle`] with a caller-built bootstrap fake.
fn start_lifecycle_with(
    bootstrap: OrchestratorArc<RearmBootstrap>,
) -> (
    OrchestratorArc<SwitchableEmbedder>,
    SearchAppState,
    OrchestratorArc<RearmBootstrap>,
    OrchestratorArc<AtomicUsize>,
) {
    let ort: OrchestratorArc<dyn crate::core::Embedder> =
        OrchestratorArc::new(FakeOrtEmbedder::new());
    let switchable = OrchestratorArc::new(SwitchableEmbedder::new(
        ort,
        test_ort_bootstrapping_active(),
    ));
    let state = SearchAppState::new(crate::core::registry::IndexRegistry::new());
    let (swap_ops, ort_builds) = FakeSwapBackOps::new();
    let ops: OrchestratorArc<dyn PythonBootstrap> = OrchestratorArc::clone(&bootstrap) as _;
    let swap_ops: OrchestratorArc<dyn SwapBackOps> = swap_ops as _;
    let task = tokio::spawn(drive_python_lifecycle(
        OrchestratorArc::clone(&switchable),
        state.clone(),
        ops,
        swap_ops,
        1,
        POLL,
    ));
    switchable.bootstrap_control().attach_task(task);
    (switchable, state, bootstrap, ort_builds)
}

fn is(sw: &SwitchableEmbedder, kind: SwitchableBackendKind, s: SwitchableBootstrapState) -> bool {
    let active = sw.active();
    active.kind == kind && active.bootstrap == s
}

/// Python serves, its supervisor gives up, ort takes over, and the re-arm
/// brings python back: `active == python`, bootstrap `Ready`. Fails on the
/// pre-#12582 code, which never left `FellBackToOrt`.
/// Test: this test.
#[tokio::test(start_paused = true)]
async fn rearm_returns_to_python_after_confirmed_death() {
    use SwitchableBackendKind::{Ort, Python};
    use SwitchableBootstrapState::{FellBackToOrt, Ready};
    let (switchable, state, bootstrap, ort_builds) = start_lifecycle(&[true, true]);

    assert!(
        wait_until(|| is(&switchable, Python, Ready)).await,
        "the startup bootstrap must swap to python"
    );
    bootstrap.kill(0);
    assert!(
        wait_until(|| is(&switchable, Ort, FellBackToOrt)).await,
        "a confirmed death must swap back to ort"
    );
    assert!(
        wait_until(|| is(&switchable, Python, Ready)).await,
        "#12582: the daemon must re-arm python after the fallback, got {:?}",
        switchable.active().bootstrap
    );

    assert_eq!(ort_builds.load(Ordering::SeqCst), 1, "one swap-back to ort");
    assert_eq!(
        bootstrap.built().len(),
        2,
        "one startup and one re-arm adapter"
    );
    assert_eq!(
        bootstrap.torn_down(),
        1,
        "the dead python handle, and only it"
    );
    assert_eq!(
        state.current_embedderd_pid(),
        Some(4242),
        "python pid slot again"
    );
    let report = switchable.bootstrap_control().report();
    assert_eq!(
        report.last_error, None,
        "a successful re-arm clears the error"
    );
    assert_eq!(
        report.next_retry_at, None,
        "nothing scheduled once python serves"
    );

    assert!(
        switchable
            .bootstrap_control()
            .shutdown(Duration::from_secs(5))
            .await,
        "shutdown must stop the lifecycle task inside its bound"
    );
}

/// A re-arm whose probe fails again leaves the daemon on ort with the error
/// recorded and the next attempt scheduled at the next backoff step; the
/// failed attempt's handle is torn down; attempts are spaced by
/// `background_retry_delay`, never a tight loop.
/// Test: this test.
#[tokio::test(start_paused = true)]
async fn rearm_failure_stays_on_ort_with_the_error_and_backs_off() {
    use SwitchableBackendKind::{Ort, Python};
    use SwitchableBootstrapState::{FellBackToOrt, Ready};
    // Startup passes, two re-arms fail, the third passes.
    let (switchable, _state, bootstrap, ort_builds) = start_lifecycle(&[true, false, false, true]);

    assert!(wait_until(|| is(&switchable, Python, Ready)).await);
    bootstrap.kill(0);
    assert!(wait_until(|| is(&switchable, Ort, FellBackToOrt)).await);
    let fell_back_at = tokio::time::Instant::now();

    // The first re-arm attempt fails; the report says why and when.
    assert!(
        wait_until(|| {
            let r = switchable.bootstrap_control().report();
            r.attempts == 2 && r.last_error.is_some() && r.next_retry_at.is_some()
        })
        .await,
        "#12582: a failed re-arm must record its error and schedule the next one"
    );
    assert!(is(&switchable, Ort, FellBackToOrt), "ort keeps serving");
    let report = switchable.bootstrap_control().report();
    let error = report.last_error.as_deref().unwrap_or_default();
    assert!(error.contains("fake readiness probe failure"), "{error}");
    let wait = report
        .next_retry_at
        .and_then(|at| at.duration_since(std::time::SystemTime::now()).ok())
        .unwrap_or_default();
    assert!(
        wait > background_retry_delay(1) - Duration::from_secs(60)
            && wait <= background_retry_delay(1),
        "the second re-arm waits the second backoff step, got {wait:?}"
    );
    assert_eq!(
        bootstrap.torn_down(),
        2,
        "the dead python handle and the failed attempt's handle are both torn down"
    );

    // Python comes back on the third re-arm.
    assert!(wait_until(|| is(&switchable, Python, Ready)).await);
    let built = bootstrap.built();
    assert_eq!(
        built.len(),
        4,
        "startup plus three re-arm attempts, no more"
    );
    // `fell_back_at` is read up to one `wait_until` step after the swap.
    assert!(built[1] + Duration::from_secs(1) - fell_back_at >= background_retry_delay(0));
    assert!(built[2] - built[1] >= background_retry_delay(1));
    assert!(built[3] - built[2] >= background_retry_delay(2));
    assert_eq!(
        ort_builds.load(Ordering::SeqCst),
        1,
        "no thrash back to ort"
    );

    assert!(
        switchable
            .bootstrap_control()
            .shutdown(Duration::from_secs(5))
            .await
    );
}

/// Seconds until the report's `next_retry_at`, or zero when none is set.
fn wait_until_next_retry(sw: &SwitchableEmbedder) -> Duration {
    sw.bootstrap_control()
        .report()
        .next_retry_at
        .and_then(|at| at.duration_since(std::time::SystemTime::now()).ok())
        .unwrap_or_default()
}

/// `true` when `wait` is the backoff step `round`, give or take a minute.
fn is_step(wait: Duration, round: usize) -> bool {
    let step = background_retry_delay(round);
    wait > step - Duration::from_secs(60) && wait <= step
}

/// Once python has served, a re-arm that fails PERMANENTLY (the launcher is
/// gone) still leaves the daemon on ort with the error, schedules the next
/// attempt, and that attempt brings python back. Fails on the first #12582
/// head, where the permanent failure set `Failed` and ended the lifecycle.
/// Test: this test.
#[tokio::test(start_paused = true)]
async fn rearm_permanent_failure_stays_on_ort_and_retries() {
    use SwitchableBackendKind::{Ort, Python};
    use SwitchableBootstrapState::{FellBackToOrt, Ready};
    // Startup finds the launcher, the first re-arm does not, the second does.
    let bootstrap = RearmBootstrap::scripted_with_launchers(&[true, true], &[true, false]);
    let (switchable, _state, bootstrap, _ort_builds) =
        start_lifecycle_with(OrchestratorArc::clone(&bootstrap));

    assert!(wait_until(|| is(&switchable, Python, Ready)).await);
    bootstrap.kill(0);
    assert!(wait_until(|| is(&switchable, Ort, FellBackToOrt)).await);

    assert!(
        wait_until(|| {
            let r = switchable.bootstrap_control().report();
            r.attempts == 2 && r.last_error.is_some() && r.next_retry_at.is_some()
        })
        .await,
        "#12582: a permanent re-arm failure must schedule the next attempt, got {:?}",
        switchable.bootstrap_control().report()
    );
    assert!(
        is(&switchable, Ort, FellBackToOrt),
        "a permanent re-arm failure must not latch Failed, got {:?}",
        switchable.active().bootstrap
    );
    let report = switchable.bootstrap_control().report();
    let error = report.last_error.as_deref().unwrap_or_default();
    assert!(error.contains("fake launcher missing"), "{error}");
    assert!(is_step(wait_until_next_retry(&switchable), 1));

    assert!(
        wait_until(|| is(&switchable, Python, Ready)).await,
        "the attempt after the permanent failure must bring python back"
    );
    assert_eq!(bootstrap.built().len(), 2, "startup plus the second re-arm");

    assert!(
        switchable
            .bootstrap_control()
            .shutdown(Duration::from_secs(5))
            .await
    );
}

/// A python that served at least the backoff cap before dying is re-armed
/// from the first backoff step; one that died sooner keeps the backoff where
/// it stopped. Fails on the first #12582 head, where the round never reset.
/// Test: this test.
#[tokio::test(start_paused = true)]
async fn rearm_backoff_restarts_after_a_healthy_run() {
    use SwitchableBackendKind::{Ort, Python};
    use SwitchableBootstrapState::{FellBackToOrt, Ready};
    // Startup passes; three re-arms fail and the fourth passes (round 4);
    // then two more re-arms pass.
    let (switchable, _state, bootstrap, _ort_builds) =
        start_lifecycle(&[true, false, false, false, true, true, true]);

    assert!(wait_until(|| is(&switchable, Python, Ready)).await);
    bootstrap.kill(0);
    assert!(wait_until(|| bootstrap.built().len() == 5 && is(&switchable, Python, Ready)).await);

    // Dies at once: the backoff stays at the cap.
    bootstrap.kill(4);
    assert!(wait_until(|| is(&switchable, Ort, FellBackToOrt)).await);
    assert!(
        wait_until(|| switchable
            .bootstrap_control()
            .report()
            .next_retry_at
            .is_some())
        .await
    );
    let wait = wait_until_next_retry(&switchable);
    assert!(
        is_step(wait, 4),
        "a short run keeps the backoff, got {wait:?}"
    );
    assert!(wait_until(|| is(&switchable, Python, Ready)).await);

    // Serves longer than the cap, then dies: the backoff starts over.
    tokio::time::sleep(background_retry_delay(usize::MAX) + Duration::from_secs(60)).await;
    bootstrap.kill(5);
    assert!(wait_until(|| is(&switchable, Ort, FellBackToOrt)).await);
    assert!(
        wait_until(|| switchable
            .bootstrap_control()
            .report()
            .next_retry_at
            .is_some())
        .await
    );
    let wait = wait_until_next_retry(&switchable);
    assert!(
        is_step(wait, 0),
        "#12582: a healthy run must reset the backoff to its first step, got {wait:?}"
    );
    assert!(wait_until(|| is(&switchable, Python, Ready)).await);
    assert_eq!(bootstrap.built().len(), 7);

    assert!(
        switchable
            .bootstrap_control()
            .shutdown(Duration::from_secs(5))
            .await
    );
}
