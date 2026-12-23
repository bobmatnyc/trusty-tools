//! The bounded, logged hook entry (#12298 AC3 and the Stop-hook skip log).
//!
//! Why: the Python Stop hook waited on the store as long as the store took,
//! and failed open silently from 2026-11-27 (#12035 comments). AC3 has a slow
//! store make the hook fail open inside its latency budget, and every skip
//! must be logged with its reason. A skip must never let a state write land.
//! What: [`run_hook_bounded`] runs a Stop payload's store work (the ledger
//! resolution, the `state.json` read, the lock, [`stamp_turn_gated`]) on a
//! worker thread and waits at most the budget, then returns. Past it, a commit
//! gate is closed: a worker that has not started writing never will; one
//! already writing is reported as still writing. Every other event runs
//! [`run_hook`] as is. Any skip appends one
//! `datg hook: <event> skipped: <reason>` line to stderr; stdout stays empty.
//! [`run_hook`] itself is unchanged, so its golden parity holds.
//! Unwired: `trusty-architect-il hook` still refuses (Architect ruling (c)).
//! Test: `a_slow_state_read_fails_the_stop_hook_open_and_writes_nothing`,
//! `a_slow_read_under_the_lock_fails_open_and_writes_nothing`,
//! `a_slow_tmux_lookup_fails_the_stop_hook_open_within_the_budget`,
//! `a_blocked_write_reports_writing_within_the_budget`,
//! `every_stop_skip_is_logged_and_writes_nothing`,
//! `a_bounded_stop_on_a_quick_store_writes_as_run_hook_does`
//! (`tests/hook_fail_open.rs`).

use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::hook::{HookEnv, HookFault, HookOut, parse_payload, run_hook, where_of};
use super::json::Json;
use super::ledger::Ledger;
use super::ops::Ctx;
use super::stamp::stamp_turn_gated;
use super::store::{Where, load_state, resolve_with};
use crate::clock::Clock;
use crate::pyjson_load::loads;
use crate::pyval::{get, to_json};

/// The Stop hook's latency budget for its store work (#12298 AC3). Above
/// [`super::hook::HOOK_LOCK_WAIT`], so a held lock still reads as `Locked`.
/// To be confirmed with the Architect before wiring, as `HOOK_LOCK_WAIT` is.
pub const HOOK_BUDGET: Duration = Duration::from_millis(1500);

/// The tmux pane-to-session lookup, owned so the Stop worker can run it.
pub type PaneLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// A Stop worker's verdict and its `stamp_turn` warnings.
pub type StopAnswer = (Result<(), HookFault>, Vec<String>);

/// What [`run_hook_bounded`] returns: the hook's output, and the worker still
/// running when the budget ran out (dropping the handle detaches it).
#[derive(Debug)]
pub struct BoundedRun {
    /// stdout, stderr (with the skip line) and the swallowed fault.
    pub out: HookOut,
    /// The timed-out worker; joining it returns its own answer
    /// ([`HookFault::Abandoned`] when the gate stopped its write).
    pub straggler: Option<JoinHandle<StopAnswer>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Open,
    Committing,
    Abandoned,
}

/// The commit gate: the worker may start writing only while the hook still waits.
#[derive(Debug)]
struct Gate(Mutex<Phase>);

impl Gate {
    fn set(&self, from_ok: impl Fn(Phase) -> bool, to: Phase) -> bool {
        let mut p = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let ok = from_ok(*p);
        if ok {
            *p = to;
        }
        ok
    }

    /// The worker's ask before its first write; `false` once abandoned.
    fn begin_commit(&self) -> bool {
        self.set(|p| p != Phase::Abandoned, Phase::Committing)
    }

    /// The hook's give-up; `false` when the worker is already writing.
    fn abandon(&self) -> bool {
        self.set(|p| p != Phase::Committing, Phase::Abandoned)
    }
}

/// The hook's start time, read once on the caller's clock, for the worker.
struct Frozen(f64);

impl Clock for Frozen {
    fn now_unix(&self) -> f64 {
        self.0
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// `datg hook: <event> skipped: <reason>` on stderr.
fn log_skip(out: &mut HookOut, event: &str) {
    if let Some(fault) = &out.skipped {
        // #12298: a skip is never silent (the Python's failed open from 2026-11-27 was).
        out.stderr
            .push_str(&format!("datg hook: {event} skipped: {fault}\n"));
    }
}

fn skipped(fault: HookFault) -> HookOut {
    HookOut {
        skipped: Some(fault),
        ..HookOut::default()
    }
}

/// The payload's `hook_event_name` when it parses as an object naming one.
fn event_of(stdin: &str) -> Option<String> {
    let v = loads(if stdin.is_empty() { "{}" } else { stdin }).ok()?;
    get(&v, "hook_event_name").map(|e| to_json(e).py_str())
}

/// Why: the wired hook entry: a slow store must not hold the Stop hook past
/// its budget, and every skip must say why (#12298 AC3, skip log).
/// What: a non-Stop payload runs [`run_hook`]. A Stop payload is parsed here
/// (no I/O); the ledger resolution (`stat`, `read_dir`, the `pane_session`
/// tmux lookup), the `state.json` read and [`stamp_turn_gated`] run on a
/// worker, waited on for at most `budget` from the call. On time, the
/// worker's warnings print as `datg: <w>`. Late, the hook returns at once:
/// [`HookFault::Budget`] when the gate closed before any write, or
/// [`HookFault::Writing`] when a write had started. `pane_session` replaces
/// [`HookEnv::pane_session`] for a Stop payload (the worker must own it).
/// Every skip, of any event, adds one `datg hook: <event> skipped: <reason>`
/// stderr line.
/// Test: `a_slow_state_read_fails_the_stop_hook_open_and_writes_nothing`,
/// `a_slow_tmux_lookup_fails_the_stop_hook_open_within_the_budget`,
/// `a_blocked_write_reports_writing_within_the_budget`,
/// `every_stop_skip_is_logged_and_writes_nothing`.
pub fn run_hook_bounded(
    stdin: &str,
    hx: &HookEnv<'_>,
    pane_session: PaneLookup,
    budget: Duration,
) -> BoundedRun {
    let start = Instant::now();
    let event = event_of(stdin);
    let label = event.clone().unwrap_or_else(|| "hook".to_owned());
    if event.as_deref() != Some("Stop") {
        let mut out = run_hook(stdin, hx);
        log_skip(&mut out, &label);
        return BoundedRun {
            out,
            straggler: None,
        };
    }
    let (mut out, straggler) = match stop_job(stdin, hx, pane_session) {
        Err(fault) => (skipped(fault), None),
        // A subagent's Stop: `run_hook` does nothing for it; the skip is still named.
        Ok(None) => {
            let out = HookOut {
                stderr: "datg hook: Stop skipped: subagent payload (agent_id)\n".to_owned(),
                ..HookOut::default()
            };
            (out, None)
        }
        Ok(Some(job)) => job.run(start, budget),
    };
    log_skip(&mut out, &label);
    BoundedRun { out, straggler }
}

/// One Stop payload's work, owned so it can leave for a worker.
struct Job {
    w: Where,
    pane_session: PaneLookup,
    lock_wait: Duration,
    payload: Json,
    now: f64,
    env_session: String,
}

fn stop_job(
    stdin: &str,
    hx: &HookEnv<'_>,
    pane_session: PaneLookup,
) -> Result<Option<Job>, HookFault> {
    let Some(payload) = parse_payload(stdin)? else {
        return Ok(None);
    };
    Ok(Some(Job {
        w: where_of(&payload, hx)?,
        pane_session,
        lock_wait: hx.lock_wait,
        payload: to_json(&payload),
        now: hx.clock.now_unix(),
        env_session: (hx.env)("DATG_SESSION").unwrap_or_default(),
    }))
}

impl Job {
    /// The worker's part: resolve, load, stamp behind the gate.
    fn work(self, gate: &Gate) -> StopAnswer {
        let clock = Frozen(self.now);
        let mut ctx = Ctx {
            clock: &clock,
            env_session: self.env_session,
            warnings: Vec::new(),
        };
        // #12298: the resolution stats files and may ask tmux, so it runs inside the budget.
        let pane = |p: &str| (self.pane_session)(p);
        let result = resolve_with(&self.w, &pane)
            .map(|paths| Ledger {
                wait: self.lock_wait,
                ..Ledger::new(paths)
            })
            .map_err(HookFault::from)
            .and_then(|ledger| {
                // `run_hook` loads the state before `hook_output`: a bad state.json skips the Stop.
                load_state(&ledger.paths)?;
                let may_write = || gate.begin_commit();
                stamp_turn_gated(&ledger, &self.payload, &mut ctx, &may_write)?;
                Ok(())
            });
        (result, ctx.warnings)
    }

    fn run(self, start: Instant, budget: Duration) -> (HookOut, Option<JoinHandle<StopAnswer>>) {
        let gate = Arc::new(Gate(Mutex::new(Phase::Open)));
        let (tx, rx) = mpsc::channel::<()>();
        let worker_gate = Arc::clone(&gate);
        let spawned =
            std::thread::Builder::new()
                .name("datg-stop".into())
                .spawn(move || -> StopAnswer {
                    let answer = self.work(&worker_gate);
                    let _ = tx.send(()); // the hook may have stopped waiting; the answer is in the handle
                    answer
                });
        let handle = match spawned {
            Ok(h) => h,
            Err(e) => return (skipped(HookFault::Spawn(e.to_string())), None),
        };
        let left = budget.saturating_sub(start.elapsed());
        match rx.recv_timeout(left) {
            // #12298: past the budget the hook returns at once, whatever the worker is doing.
            Err(RecvTimeoutError::Timeout) => {
                let fault = if gate.abandon() {
                    HookFault::Budget(budget)
                } else {
                    HookFault::Writing(budget)
                };
                return (skipped(fault), Some(handle));
            }
            // A dropped sender is a worker that died: `join` below reads it as `Lost`.
            Ok(()) | Err(RecvTimeoutError::Disconnected) => {}
        }
        let (result, warnings) = handle
            .join()
            .unwrap_or_else(|_| (Err(HookFault::Lost), Vec::new()));
        let mut out = HookOut::default();
        for w in warnings {
            out.stderr.push_str(&format!("datg: {w}\n"));
        }
        out.skipped = result.err();
        (out, None)
    }
}
