//! Auto-resume circuit breaker for a session whose runtime keeps dying (#6568).
//!
//! Why: `runtime_reap` marks a session `Stopped` when the pane's runtime exits,
//! and the daemon's auto-resume sweep (the `tm supervisor` poller before
//! #10356) auto-resumes any `Stopped` record whose stop nobody asked for. For a session whose pane SURVIVED the runtime exit, `resume` takes
//! the #2148 re-attach branch — it verifies the pane is alive and flips the
//! record back to `Active` WITHOUT relaunching anything in that pane. The pane
//! is still the bare shell the reaper just classified, so the next reap tick
//! marks it `Stopped` again. That is a stable two-step cycle, and it ran for
//! seven sessions for the full 48 hours of the audit: 2,170 stops against 2,128
//! resumes, one pair every 60-70 seconds, each doing real tmux and store work.
//!
//! What: the policy is a counter and a window. Each auto-resume stamps
//! `last_auto_resume_at`. Each runtime-exit stop asks
//! [`evaluate`](crate::session_manager::resume_breaker::evaluate) whether this
//! death came within the configured `flap_window` of that stamp; if it did, the
//! consecutive count rises, and at the configured `max_consecutive` the
//! session is PARKED — the reaper writes
//! [`StopCause::ResumeFlapping`](crate::session_manager::record::StopCause::ResumeFlapping)
//! instead of `Unexpected`, `is_auto_resumable` goes false, and no automatic
//! path relaunches it again. A death OUTSIDE the window resets the count: a
//! session that ran for a while and then crashed is not flapping.
//!
//! This does not change `auto_resume` control-state semantics. `auto_resume`
//! still decides WHETHER automatic resumes happen at all; the breaker only
//! decides that ONE session has exhausted its budget, and it is expressed
//! through the existing `stop_cause` gate every automatic caller already reads.
//! An operator's own `tm session resume` is unaffected and clears the park.
//!
//! The counter is kept beside the store rather than on `SessionRecord` because
//! it is supervision bookkeeping, not session identity: the daemon and the
//! `tm supervisor` process are separate processes, so it must be persisted.
//! The PARK itself lives on the record, so a lost sidecar can never un-park
//! anything.
//!
//! #10356 (owner ruling D73): for `boot_grace` after the manager starts, a
//! runtime exit is not counted at all, so a cold-start storm cannot park the
//! fleet. See [`DEFAULT_BOOT_GRACE_SECS`] for the default.
//!
//! #14317: a total limit on top of the streak. A session gets at most
//! `MAX_AUTO_RESUMES` counted automatic resumes in any 24 hours; a slow death
//! after the last one parks it, and `resume_auto` refuses and parks it on
//! every path that reached `Stopped` without the breaker. A resume inside the
//! boot grace is not counted. A hand resume or a finished run sets the total
//! back. The counter FAILS CLOSED: a corrupt or unreadable file stops every
//! automatic resume and is never overwritten; a hand resume still works.
//!
//! Test: `resume_breaker_tests.rs`.
//!
//! [`DEFAULT_BOOT_GRACE_SECS`]: crate::session_manager::resume_breaker::DEFAULT_BOOT_GRACE_SECS

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use tracing::warn;

use super::record::ManagedSessionId;
use super::resume_breaker_lock::CounterLock;

/// Counted automatic resumes one session may get in 24 hours (#14317).
///
/// Why: a run that dies minutes after each resume never trips the 120 s
/// streak, so it was resumed without end, with model cost each time. Five a
/// day is the issue's judgement; it is not configurable, because the park
/// reason on the record states it.
/// Test: `slow_deaths_are_parked_after_five_auto_resumes`.
pub const MAX_AUTO_RESUMES: usize = 5;

/// The window [`MAX_AUTO_RESUMES`] is counted over, in seconds (#14317).
pub const AUTO_RESUME_TOTAL_WINDOW_SECS: i64 = 24 * 60 * 60;

/// The log target of every park and refusal line, the #2621 park signal.
const PARK_TARGET: &str = "trusty_mpm::resume_park";

/// Default flap window: a death this soon after an auto-resume counts (#6568).
///
/// The observed cycle was 60-70 seconds end to end, so 120 seconds catches it
/// with margin while leaving a session that ran for minutes uncounted.
pub const DEFAULT_FLAP_WINDOW_SECS: u64 = 120;

/// Default consecutive fast deaths before auto-resume is parked (#6568).
///
/// Five cycles is roughly five minutes of thrash — long enough that a genuine
/// transient (a machine waking, a tmux server restart) rides it out, short
/// enough that a permanent flap stops costing work almost immediately.
pub const DEFAULT_MAX_CONSECUTIVE: u32 = 5;

/// Environment override for [`DEFAULT_FLAP_WINDOW_SECS`]. Zero disables the
/// breaker (no death is ever inside a zero-length window).
pub const ENV_FLAP_WINDOW_SECS: &str = "TRUSTY_MPM_RESUME_FLAP_WINDOW_SECS";

/// Environment override for [`DEFAULT_MAX_CONSECUTIVE`].
pub const ENV_MAX_CONSECUTIVE: &str = "TRUSTY_MPM_RESUME_FLAP_THRESHOLD";

/// Default boot grace: runtime exits this soon after the manager starts do not
/// count toward the breaker (#10356, owner ruling D73).
///
/// Why: on 2026-10-27 a reboot brought the whole fleet back at once. Each boot
/// recreate-to-reap cycle took about 30 seconds, and the breaker parked every
/// session after about 5 minutes (5 cycles). A cold start races slow host
/// services (login keychain, network, a loaded CPU) that a healthy session
/// rides out within minutes, so the boot storm must not spend the flap budget.
/// 600 seconds is twice the observed time to park, so the 10-27 boot would have
/// parked nothing. The cost is bounded: a session that really flaps runs about
/// ten extra cycles (one per sweep-plus-reap, about 60 seconds) before its
/// streak starts counting, and is then parked on the normal schedule.
/// What: the `boot_grace` default in [`ResumeBreakerConfig::default`].
/// Test: `config_defaults`.
pub const DEFAULT_BOOT_GRACE_SECS: u64 = 600;

/// Environment override for [`DEFAULT_BOOT_GRACE_SECS`]. Zero disables the
/// grace window.
pub const ENV_BOOT_GRACE_SECS: &str = "TRUSTY_MPM_RESUME_BOOT_GRACE_SECS";

/// The breaker's two tunables.
///
/// Why: N and K have to be settable without a rebuild — the right values depend
/// on how long a healthy session on this host takes to come up — and settable
/// from a test without touching the process environment.
/// What: `flap_window` is N (how soon after an auto-resume a death counts) and
/// `max_consecutive` is K (how many in a row park the session). `boot_grace`
/// (#10356) is how long after the manager starts a death is not counted.
/// Test: `config_defaults`, `config_env_parsing`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeBreakerConfig {
    /// A runtime exit within this long of the last auto-resume is a flap.
    pub flap_window: Duration,
    /// Consecutive flaps that park the session. `0` is normalised to `1`.
    pub max_consecutive: u32,
    /// #10356: deaths inside this long of manager start are not counted.
    pub boot_grace: Duration,
}

impl Default for ResumeBreakerConfig {
    fn default() -> Self {
        Self {
            flap_window: Duration::from_secs(DEFAULT_FLAP_WINDOW_SECS),
            max_consecutive: DEFAULT_MAX_CONSECUTIVE,
            boot_grace: Duration::from_secs(DEFAULT_BOOT_GRACE_SECS),
        }
    }
}

impl ResumeBreakerConfig {
    /// Build the config from the process environment.
    ///
    /// Why: the daemon is launched unattended by launchd, which can only pass
    /// configuration through the environment.
    /// What: delegates to [`Self::from_env_with`] over [`std::env::var`].
    /// Test: covered through `from_env_with` by `config_env_parsing`.
    pub fn from_env() -> Self {
        Self::from_env_with(|k| std::env::var(k).ok())
    }

    /// Build the config from an injectable environment resolver.
    ///
    /// What: an absent or unparsable value keeps the default. A zero window is
    /// honoured (it disables the breaker); a zero threshold is normalised to
    /// `1`, because parking on the zeroth flap would park a session that never
    /// flapped. A zero boot grace is honoured (no grace).
    /// Test: `config_defaults`, `config_env_parsing`,
    /// `a_zero_window_disables_the_breaker`.
    pub fn from_env_with(get: impl Fn(&str) -> Option<String>) -> Self {
        let defaults = Self::default();
        let flap_window = get(ENV_FLAP_WINDOW_SECS)
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(Duration::from_secs)
            .unwrap_or(defaults.flap_window);
        let max_consecutive = get(ENV_MAX_CONSECUTIVE)
            .and_then(|v| v.trim().parse::<u32>().ok())
            .map(|k| k.max(1))
            .unwrap_or(defaults.max_consecutive);
        let boot_grace = get(ENV_BOOT_GRACE_SECS)
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(Duration::from_secs)
            .unwrap_or(defaults.boot_grace);
        Self {
            flap_window,
            max_consecutive,
            boot_grace,
        }
    }
}

/// One session's flap bookkeeping.
///
/// Why: the decision needs both halves — when the session was last auto-resumed
/// and how many fast deaths have followed in a row — and they must move
/// together.
/// What: `last_auto_resume_at` is `None` until an automatic path resumes this
/// session; `consecutive` counts deaths inside the window since the last reset.
/// `auto_resumes` (#14317) holds the counted resumes of the last 24 hours; a
/// streak reset keeps it, and only a hand resume or a finished run clears it.
/// An older `tm` ignores the field and drops it when it rewrites the file.
/// Test: `resume_breaker_tests.rs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlapState {
    /// When an automatic path last resumed this session.
    #[serde(default)]
    pub last_auto_resume_at: Option<DateTime<Utc>>,
    /// Consecutive runtime exits inside the flap window.
    #[serde(default)]
    pub consecutive: u32,
    /// #14317: when each counted automatic resume of the last 24 hours ran.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub auto_resumes: Vec<DateTime<Utc>>,
}

/// Whether a resume at `at` still counts toward the total at `now` (#14317).
///
/// What: true while less than 24 hours have passed. A resume stamped in the
/// future (a clock step backwards) still counts: the total fails closed.
/// Test: `the_total_window_is_24_hours`.
fn in_total_window(at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    now.signed_duration_since(at) < TimeDelta::seconds(AUTO_RESUME_TOTAL_WINDOW_SECS)
}

/// The counted automatic resumes of `state` inside 24 hours of `now` (#14317).
///
/// Why: the 24 h boundary is policy, so it is a pure function of the clock
/// passed in rather than a read of `Utc::now()`.
/// Test: `the_total_window_is_24_hours`, `resumes_older_than_24h_do_not_count`.
pub fn counted_resumes(state: &FlapState, now: DateTime<Utc>) -> usize {
    state
        .auto_resumes
        .iter()
        .filter(|at| in_total_window(**at, now))
        .count()
}

/// Why [`ResumeBreakerStore::auto_resume_check`] refused an automatic resume.
///
/// Test: `a_sixth_resume_is_refused_after_boot_reconcile`,
/// `a_corrupt_counter_file_refuses_auto_resume`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoResumeRefusal {
    /// The counter file cannot be read; carries the operator alert.
    Unreadable(String),
    /// The session used its total; carries the counted resumes.
    Exhausted {
        /// Counted automatic resumes inside the last 24 hours.
        resumes: usize,
    },
}

/// The operator alert for a counter file that cannot be kept (#14317).
///
/// Why: a refused automatic resume must say why and give the way out, or the
/// fleet silently stays down.
/// What: names the file, the failure, the repair and the hand-resume command.
/// Test: `a_refused_auto_resume_names_the_counter_file_and_the_hand_resume_command`.
pub fn counter_alert(path: &Path, failure: &str) -> String {
    format!(
        "auto-resume stopped for every session of this daemon (#14317): the resume counter \
         {} {failure}. Repair or remove that file to restart automatic resume; until then \
         resume a session by hand with `tm session resume <id>`",
        path.display()
    )
}

/// What [`evaluate`] decided about one runtime-exit stop.
///
/// Why: the caller has to distinguish "not flapping" from "flapping but not yet
/// parked" from "park it", and a bool cannot carry the count the log line needs.
/// What: `Reset` when this death is not attributable to a recent auto-resume;
/// `Counting` while the streak is below the threshold; `Park` once it reaches it.
/// Test: `evaluate_*` in `resume_breaker_tests.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakerVerdict {
    /// Not a flap — the streak restarts at zero.
    Reset,
    /// A flap, but the session still has budget left.
    Counting {
        /// The streak length after counting this death.
        consecutive: u32,
    },
    /// The streak reached the threshold — park auto-resume for this session.
    Park {
        /// The streak length that tripped the breaker.
        consecutive: u32,
    },
    /// #14317: not a fast death, but the session used its total of
    /// [`MAX_AUTO_RESUMES`] in 24 hours — park it.
    Exhausted {
        /// Counted automatic resumes inside the last 24 hours.
        resumes: usize,
    },
}

impl BreakerVerdict {
    /// The streak length this verdict carries (`0` for [`Self::Reset`] and
    /// [`Self::Exhausted`]).
    pub fn consecutive(&self) -> u32 {
        match self {
            Self::Reset | Self::Exhausted { .. } => 0,
            Self::Counting { consecutive } | Self::Park { consecutive } => *consecutive,
        }
    }
}

/// Decide what one runtime-exit stop means for a session's resume budget.
///
/// Why: this is the whole policy, and keeping it a pure function of (config,
/// state, now) means the flap can be reproduced in a unit test in microseconds
/// rather than by waiting out real 60-second cycles.
/// What: a death with no recorded auto-resume, or one that landed at or after
/// `flap_window` past the last auto-resume, is [`BreakerVerdict::Reset`] — the
/// session ran long enough that relaunching it is still the right answer.
/// Otherwise the streak increments; at `max_consecutive` it is
/// [`BreakerVerdict::Park`], below it [`BreakerVerdict::Counting`]. A `now`
/// EARLIER than the stamp (a clock step backwards) is treated as outside the
/// window and resets, because a negative age is not evidence of a fast death.
/// Test: `evaluate_resets_without_a_prior_auto_resume`,
/// `evaluate_resets_for_a_slow_death`, `evaluate_counts_a_fast_death`,
/// `evaluate_parks_at_the_threshold`, `evaluate_resets_on_a_backwards_clock`,
/// `a_zero_window_disables_the_breaker`.
pub fn evaluate(
    cfg: &ResumeBreakerConfig,
    state: &FlapState,
    now: DateTime<Utc>,
) -> BreakerVerdict {
    let Some(last) = state.last_auto_resume_at else {
        // Nothing auto-resumed this session, so this death is not evidence that
        // auto-resume is failing to fix anything.
        return BreakerVerdict::Reset;
    };
    let age = now.signed_duration_since(last);
    // A negative age means the clock moved; `to_std` fails and we reset rather
    // than treat an impossible age as the fastest possible death.
    let Ok(age) = age.to_std() else {
        return BreakerVerdict::Reset;
    };
    if age >= cfg.flap_window {
        return BreakerVerdict::Reset;
    }
    let consecutive = state.consecutive.saturating_add(1);
    if consecutive >= cfg.max_consecutive.max(1) {
        BreakerVerdict::Park { consecutive }
    } else {
        BreakerVerdict::Counting { consecutive }
    }
}

/// Persisted per-session flap counters, stored beside the session store.
///
/// Why: the reaper (in the daemon) and the poller (in `tm supervisor`) run in
/// SEPARATE PROCESSES, so an in-memory counter never sees the other half of the
/// cycle — the daemon's `last_auto_resume_at` stays `None`, every death
/// evaluates as `Reset`, and the breaker cannot trip. The file is therefore
/// authoritative, exactly as `sessions.json` is: every read reloads it and every
/// write goes out atomically, through the shared [`super::json_file`]
/// primitives `SessionStore` uses for the sibling file in the same directory.
/// What: a `HashMap<session id, FlapState>`. [`Self::reload`] re-reads on every
/// access; [`Self::persist`] stages through a per-instance temp file and renames.
///
/// Deliberately WITHOUT the (mtime, len) fingerprint short-circuit
/// `SessionStore` uses, because this payload defeats it. One cycle restamps a
/// fixed-width timestamp and steps a counter `1`→`2`→`3`, so the serialized
/// length does not move and freshness would rest on mtime alone; on a
/// filesystem with 1-second mtime resolution the supervisor's stamp and the
/// daemon's read can land in the same tick, compare equal, and skip the reload
/// that is the entire point of this file. The sidecar is a few hundred bytes
/// read about once a minute per process, so the stat saves nothing worth that
/// risk. `SessionStore`'s own use of the fingerprint is unaffected — its
/// records change length on almost every transition.
///
/// Why the lock (#14317): the file carries the 24-hour total of counted
/// automatic resumes, and two processes rewrite it — the daemon, and
/// `tm __run-finished` (`run_finished::record_run_finished`), which clears a
/// finished session's row. A writer that writes back a map it read before the
/// other's write erases that write, and a lost counted resume lets a sixth
/// automatic resume run inside 24 hours. So every reload → change → write
/// ([`Self::note_auto_resume_with`], [`Self::note_operator_resume`],
/// [`Self::record_death`]) runs under one exclusive `flock` on the
/// `resume-breaker.json.lock` sidecar (`resume_breaker_lock::CounterLock`),
/// whichever process runs it. A lock that cannot be taken is handled as an
/// unwritable counter: no automatic resume, nothing written.
/// Test: `two_counter_writers_do_not_lose_a_counted_resume_14317`.
///
/// #14317: the file FAILS CLOSED. A file that is absent is zero history; one
/// that cannot be read or parsed marks the store unreadable, which refuses
/// every automatic resume ([`Self::auto_resume_check`]) and every write
/// ([`Self::persist`]), so a corrupt file is never replaced by a guess. A
/// runtime-exit reconcile still never fails on the counter: a death is then
/// simply not counted.
/// Test: `store_round_trips_state`, `store_survives_a_missing_file`,
/// `store_survives_a_corrupt_file`,
/// `two_managers_over_one_data_dir_still_park_a_flapping_session`.
#[derive(Debug)]
pub struct ResumeBreakerStore {
    path: PathBuf,
    tmp_path: PathBuf,
    states: HashMap<String, FlapState>,
    /// #10356: when this store was opened, which is when its manager started.
    /// The boot grace window is measured from here.
    opened_at: std::time::Instant,
    /// #14317: why the last read of the file failed; `None` after a good read.
    unreadable: Option<String>,
    /// #14317: a test parks the next write here, after its reload.
    #[cfg(test)]
    pub(crate) pause_before_persist: Option<PersistPause>,
}

/// A test's pause before a write: signal the first, then wait for the second.
#[cfg(test)]
pub(crate) type PersistPause = (
    tokio::sync::oneshot::Sender<()>,
    tokio::sync::oneshot::Receiver<()>,
);

impl ResumeBreakerStore {
    /// File name of the sidecar inside the session-manager data directory.
    pub const FILE_NAME: &'static str = "resume-breaker.json";

    /// Open the sidecar under `data_dir`, loading whatever is there.
    ///
    /// What: reads `<data_dir>/resume-breaker.json`. Never an error: a missing
    /// file is an empty map, and an unreadable or unparsable one opens an
    /// empty store marked unreadable (#14317), which refuses automatic
    /// resume until the file is repaired or removed.
    /// Test: `store_survives_a_missing_file`, `store_survives_a_corrupt_file`.
    pub async fn load(data_dir: &Path) -> Self {
        let path = data_dir.join(Self::FILE_NAME);
        let tmp_path = super::json_file::staging_path(&path);
        let mut store = Self {
            path,
            tmp_path,
            states: HashMap::new(),
            opened_at: std::time::Instant::now(),
            unreadable: None,
            #[cfg(test)]
            pause_before_persist: None,
        };
        store.reload().await;
        store
    }

    /// Re-read the sidecar from disk, unconditionally.
    ///
    /// Why (#6568): this is the whole cross-process fix. `note_auto_resume` runs
    /// in `tm supervisor` and `record_death` runs in the daemon; without a
    /// reload the daemon never observes the supervisor's stamp, so every death
    /// evaluates as `Reset` and the breaker is inert in production while passing
    /// every single-process test.
    ///
    /// Unconditional, with no (mtime, len) short-circuit: this payload keeps a
    /// constant serialized length across a cycle, so the fingerprint would rest
    /// on mtime alone and a coarse-mtime filesystem could skip the very reload
    /// this exists for. See the type's doc for the full reasoning.
    /// What: reads and replaces the map, and clears the unreadable mark. A
    /// read or parse failure keeps the map already in memory, logs, and marks
    /// the store unreadable (#14317); it never errors. A file that is simply
    /// absent is a legitimate empty state, not a failure.
    /// Test: `an_external_write_is_picked_up_by_the_next_read`,
    /// `two_managers_over_one_data_dir_still_park_a_flapping_session`,
    /// `a_corrupt_counter_file_refuses_auto_resume`.
    async fn reload(&mut self) {
        let failure = match tokio::fs::read_to_string(&self.path).await {
            Ok(body) => match serde_json::from_str(&body) {
                Ok(states) => {
                    self.states = states;
                    None
                }
                Err(e) => Some(format!("cannot be parsed ({e})")),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Absent is a legitimate state, not a failure: nothing has
                // flapped yet, or the file was cleaned up between passes.
                self.states.clear();
                None
            }
            Err(e) => Some(format!("cannot be read ({e})")),
        };
        if let Some(failure) = &failure {
            warn!(
                path = %self.path.display(),
                "resume-breaker: sidecar {failure}; automatic resume is refused until it is \
                 repaired or removed (#14317)"
            );
        }
        self.unreadable = failure;
    }

    /// Take the counter lock; a failure is the operator alert (#14317).
    async fn lock(&self) -> Result<CounterLock, String> {
        CounterLock::acquire(&self.path).await.map_err(|e| {
            counter_alert(
                &self.path,
                &format!("cannot be written (its lock cannot be taken: {e})"),
            )
        })
    }

    /// Write under `lock`; a lock that was not taken is a failed write.
    async fn persist_locked(&mut self, lock: &Result<CounterLock, String>) -> Result<(), String> {
        match lock {
            Ok(_) => self.persist().await,
            Err(alert) => Err(alert.clone()),
        }
    }

    /// The alert for an unreadable counter, or `None` after a good read.
    fn unreadable_alert(&self) -> Option<String> {
        self.unreadable
            .as_deref()
            .map(|failure| counter_alert(&self.path, failure))
    }

    /// Whether `grace` has not yet run out since this store was opened (#10356).
    ///
    /// Test: `deaths_inside_the_boot_grace_are_not_counted`.
    pub fn in_boot_grace(&self, grace: Duration) -> bool {
        self.opened_at.elapsed() < grace
    }

    /// Move the boot instant `by` into the past, so a test can end the grace
    /// window without sleeping (#10356).
    #[cfg(test)]
    pub(crate) fn backdate_boot(&mut self, by: Duration) {
        if let Some(earlier) = self.opened_at.checked_sub(by) {
            self.opened_at = earlier;
        }
    }

    /// This session's current bookkeeping, reconciled with disk first.
    pub async fn state_of(&mut self, id: &ManagedSessionId) -> FlapState {
        self.reload().await;
        self.states
            .get(&id.to_string())
            .cloned()
            .unwrap_or_default()
    }

    /// Record that an AUTOMATIC path just resumed this session, as a counted
    /// resume.
    ///
    /// Why: the stamp is what makes the next death attributable, and it is
    /// written in a DIFFERENT process from the one that reads it — so it
    /// reloads before mutating, or it would write back a map missing every row
    /// the daemon added since this process last looked.
    /// What: [`Self::note_auto_resume_with`] with `counted = true`.
    /// Test: `a_fast_death_after_an_auto_resume_counts`,
    /// `two_managers_over_one_data_dir_still_park_a_flapping_session`.
    pub async fn note_auto_resume(
        &mut self,
        id: &ManagedSessionId,
        now: DateTime<Utc>,
    ) -> Result<(), String> {
        self.note_auto_resume_with(id, now, true).await
    }

    /// Stamp an automatic resume, counting it toward the total when `counted`.
    ///
    /// What: reloads, stamps `last_auto_resume_at = now` (keeping
    /// `consecutive`), drops resumes older than 24 hours, appends `now` to the
    /// total when `counted` (#14317: false inside the boot grace), persists.
    /// An unreadable file, a lock not taken or a failed write is
    /// `Err(<operator alert>)`: the caller must not launch a resume it could
    /// not count. Runs under the counter lock (#14317).
    /// Test: `resumes_in_boot_grace_do_not_count`,
    /// `an_unwritable_counter_file_refuses_auto_resume`,
    /// `two_counter_writers_do_not_lose_a_counted_resume_14317`.
    pub async fn note_auto_resume_with(
        &mut self,
        id: &ManagedSessionId,
        now: DateTime<Utc>,
        counted: bool,
    ) -> Result<(), String> {
        // #14317: both counter writers reload and write under one lock.
        let _lock = self.lock().await?;
        self.reload().await;
        if let Some(alert) = self.unreadable_alert() {
            return Err(alert);
        }
        let entry = self.states.entry(id.to_string()).or_default();
        entry.last_auto_resume_at = Some(now);
        entry.auto_resumes.retain(|at| in_total_window(*at, now));
        if counted {
            entry.auto_resumes.push(now);
        }
        self.persist().await
    }

    /// Whether an automatic resume of this session may run at `now` (#14317).
    ///
    /// Why: boot reconcile, adoption and the tmux route mark a session
    /// `Stopped` without the breaker, so a limit checked only at death leaks;
    /// `resume_auto` asks here first, on every path.
    /// What: reloads; an unreadable file is [`AutoResumeRefusal::Unreadable`],
    /// [`MAX_AUTO_RESUMES`] or more counted resumes inside 24 hours of `now`
    /// is [`AutoResumeRefusal::Exhausted`]. Writes nothing.
    /// Test: `a_sixth_resume_is_refused_after_boot_reconcile`,
    /// `a_corrupt_counter_file_refuses_auto_resume`.
    pub async fn auto_resume_check(
        &mut self,
        id: &ManagedSessionId,
        now: DateTime<Utc>,
    ) -> Result<(), AutoResumeRefusal> {
        let state = self.state_of(id).await;
        if let Some(alert) = self.unreadable_alert() {
            return Err(AutoResumeRefusal::Unreadable(alert));
        }
        let resumes = counted_resumes(&state, now);
        if resumes >= MAX_AUTO_RESUMES {
            return Err(AutoResumeRefusal::Exhausted { resumes });
        }
        Ok(())
    }

    /// Record that an OPERATOR resumed this session, or that its run finished,
    /// clearing its streak and its total.
    ///
    /// Why: a manual resume is the operator saying the cause is addressed. If it
    /// did not clear the streak, a session unparked by hand would re-park on its
    /// very next fast death instead of getting a fresh budget. #14317: a
    /// finished run clears the total the same way
    /// (`run_finished::record_run_finished`).
    /// What: reloads, drops the entry — an absent entry IS the zero state, so
    /// this also keeps the sidecar from accumulating rows for healthy sessions —
    /// and persists, under the counter lock. An unreadable file is left as it
    /// is, and a lock not taken skips the write with a warning (#14317); the
    /// resume itself still goes ahead.
    /// Test: `an_operator_resume_forgives_the_streak`,
    /// `an_in_place_reactivate_forgives_the_streak`,
    /// `a_hand_resume_resets_the_total`, `a_finished_run_resets_the_total`,
    /// `a_corrupt_counter_file_refuses_auto_resume`.
    pub async fn note_operator_resume(&mut self, id: &ManagedSessionId) {
        // #14317: `tm __run-finished` writes here too; same lock as the daemon.
        let lock = self.lock().await;
        self.reload().await;
        if self.unreadable.is_some() {
            return;
        }
        if self.states.remove(&id.to_string()).is_some()
            && let Err(alert) = self.persist_locked(&lock).await
        {
            warn!(target: PARK_TARGET, id = %id, "{alert}");
        }
    }

    /// Apply one runtime-exit stop and return what it means.
    ///
    /// What: reloads (so the other process's stamp is visible), evaluates
    /// through [`evaluate`]. A death that is not a `Park` is
    /// [`BreakerVerdict::Exhausted`] when the session already has
    /// [`MAX_AUTO_RESUMES`] counted resumes inside 24 hours of `now` (#14317).
    /// It then stores the result — `Reset` and `Exhausted` clear the stamp and
    /// the count, so the NEXT death is not attributed to a resume that is now
    /// old news, and keep the 24 h total; `Counting`/`Park` keep the stamp and
    /// store the new count. An unreadable file counts nothing and is `Reset`,
    /// and nothing is written.
    /// Test: `a_reset_forgets_the_stamp_as_well_as_the_count`,
    /// `a_fast_death_after_an_auto_resume_counts`,
    /// `two_managers_over_one_data_dir_still_park_a_flapping_session`,
    /// `resumes_older_than_24h_do_not_count`.
    pub async fn record_death(
        &mut self,
        id: &ManagedSessionId,
        cfg: &ResumeBreakerConfig,
        now: DateTime<Utc>,
    ) -> BreakerVerdict {
        // #14317: evaluated even without the lock; only the write is skipped.
        let lock = self.lock().await;
        let state = self.state_of(id).await;
        if self.unreadable.is_some() {
            return BreakerVerdict::Reset;
        }
        let mut verdict = evaluate(cfg, &state, now);
        let resumes = counted_resumes(&state, now);
        if !matches!(verdict, BreakerVerdict::Park { .. }) && resumes >= MAX_AUTO_RESUMES {
            verdict = BreakerVerdict::Exhausted { resumes };
        }
        let mut kept = state;
        kept.auto_resumes.retain(|at| in_total_window(*at, now));
        match verdict {
            BreakerVerdict::Reset | BreakerVerdict::Exhausted { .. } => {
                kept.last_auto_resume_at = None;
                kept.consecutive = 0;
            }
            BreakerVerdict::Counting { consecutive } | BreakerVerdict::Park { consecutive } => {
                kept.consecutive = consecutive;
            }
        }
        if kept == FlapState::default() {
            self.states.remove(&id.to_string());
        } else {
            self.states.insert(id.to_string(), kept);
        }
        if let Err(alert) = self.persist_locked(&lock).await {
            warn!(target: PARK_TARGET, id = %id, "{alert}");
        }
        verdict
    }

    /// Write the map back atomically.
    ///
    /// Why: a plain truncate-and-rewrite lets the other process read a torn
    /// file — the hazard `SessionStore::save` documents for the sibling file in
    /// this same directory. Routing through [`super::json_file::write_atomic`]
    /// means there is one implementation of that rule, not two.
    /// What: refuses while the store is unreadable (#14317), so a corrupt file
    /// is never replaced. Otherwise serialises, stages through this instance's
    /// private temp path, and renames. Records no fingerprint — [`Self::reload`]
    /// re-reads unconditionally. A failure is `Err(<operator alert>)`.
    /// Test: `a_corrupt_counter_file_refuses_auto_resume`,
    /// `store_survives_a_corrupt_file`.
    async fn persist(&mut self) -> Result<(), String> {
        #[cfg(test)]
        if let Some((reached, go)) = self.pause_before_persist.take() {
            let _ = reached.send(());
            let _ = go.await;
        }
        if let Some(alert) = self.unreadable_alert() {
            return Err(alert);
        }
        let body = serde_json::to_string_pretty(&self.states)
            .map_err(|e| counter_alert(&self.path, &format!("cannot be serialised ({e})")))?;
        super::json_file::write_atomic(&self.path, &self.tmp_path, &body)
            .await
            .map_err(|e| counter_alert(&self.path, &format!("cannot be written ({e})")))
    }
}

/// The manager-side wiring the breaker owns (#6568).
///
/// Why: `manager.rs` sits at the 500-SLOC production cap, and these methods are
/// the breaker's rather than the manager's — keeping them beside the policy
/// they implement means the resume/park pair cannot drift from [`evaluate`].
/// Same extraction precedent `reconcile.rs` and `create.rs` set for that file.
impl super::SessionManager {
    /// Resume a session on behalf of an AUTOMATIC path.
    ///
    /// Why: the breaker only means anything if the two halves of the cycle can
    /// be told apart. An auto-resume must STAMP the attempt so the next runtime
    /// exit can be attributed to it; an operator's resume must CLEAR the streak.
    /// One function doing both would let every auto-resume reset the counter it
    /// is supposed to be filling, and the breaker could never trip.
    /// What: [`super::SessionManager::resume`]'s shared body, followed by
    /// [`ResumeBreakerStore::note_auto_resume`]. The caller still owns the
    /// `is_auto_resumable` gate — this does not re-check it, exactly as `resume`
    /// does not. With no relauncher installed (#10356) it marks the record
    /// `Errored`, does not stamp the breaker, and returns
    /// `ManagedError::AutoResumeRecorded`. #14317: before anything moves it
    /// asks `auto_resume_budget`, which refuses with
    /// `ManagedError::AutoResumeRefused` and touches nothing else; a stamp that
    /// cannot be written marks the record `Errored` and launches nothing.
    /// Test: `the_supervisor_parks_a_flapping_session_after_k_cycles` in
    /// `resume_breaker_tests.rs`; `an_auto_resume_without_a_relauncher_fails_closed`
    /// in `relaunch_tests.rs`; `a_sixth_resume_is_refused_after_boot_reconcile`,
    /// `an_unwritable_counter_file_refuses_auto_resume`.
    ///
    /// #8233 (owner ruling 2026-09-18): `resume_inner` only prepares the PANE.
    /// It marked the record `Active` and returned, so an auto-resume whose pane
    /// had died produced a bare shell behind an `Active` record and every later
    /// operator resume refused with "cannot resume a session in state 'active'".
    /// The installed [`super::relaunch::RuntimeRelauncher`] runs the same
    /// adapter path and the same post-send verification the interactive resume
    /// uses; a relaunch that produces no verified runtime demotes the record to
    /// `Errored` and fails the call, so `Active` after this function means a
    /// runtime was SEEN.
    pub async fn resume_auto(
        &self,
        id: &ManagedSessionId,
    ) -> Result<super::SessionRecord, super::manager::ManagedError> {
        // #8233 item 4: refuse before the breaker stamp, the relaunch and the
        // `mark_errored` below, so a session the operator's resume already
        // holds gets no second launch line and no appended error from this
        // tick. Dropped on every exit path, including each `?` and a cancelled
        // poller future.
        let _in_flight = self.begin_resume(id)?;
        // #14317: the total limit and a readable counter, before the pane or
        // the record moves.
        self.auto_resume_budget(id, Utc::now()).await?;
        let record = self.resume_inner(id).await?;
        // #10356: no relauncher means nothing can put a runtime in the pane.
        // Fail closed before the breaker stamp, so the attempt neither stays
        // `Active` nor counts toward the #6568 flap streak.
        let Some(relauncher) = self.relauncher() else {
            let msg = "auto-resume refused: no runtime relauncher is installed in this \
                       process, so no runtime can be launched in the pane"
                .to_owned();
            if let Err(e) = self.mark_errored(id, &msg).await {
                tracing::error!(id = %id, "could not mark an unlaunchable auto-resume errored: {e}");
            }
            return Err(super::manager::ManagedError::AutoResumeRecorded(msg));
        };
        // #14317: a resume inside the boot grace is not counted, and a stamp
        // that cannot be kept launches nothing. The stamp precedes the
        // relaunch, so a failed relaunch counts.
        let counted = !self.in_resume_boot_grace().await;
        let stamp = self
            .resume_breaker
            .write()
            .await
            .note_auto_resume_with(id, Utc::now(), counted)
            .await;
        if let Err(alert) = stamp {
            warn!(target: PARK_TARGET, id = %id, "{alert}");
            if let Err(e) = self.mark_errored(id, &alert).await {
                tracing::error!(id = %id, "could not mark an uncounted auto-resume errored: {e}");
            }
            return Err(super::manager::ManagedError::AutoResumeRecorded(alert));
        }
        if let Err(msg) = relauncher.relaunch(&record).await {
            let msg = format!("auto-resume relaunch did not take: {msg}");
            // Fail-closed: the record must not stay `Active` behind a pane with
            // nothing in it. `mark_errored` is best-effort in the sense that a
            // store failure must not mask the relaunch failure below.
            if let Err(e) = self.mark_errored(id, &msg).await {
                tracing::error!(id = %id, "could not mark a failed auto-resume errored: {e}");
            }
            // #8233 round 3, finding 3: typed as ALREADY RECORDED. The
            // supervisor's generic arm used to mark the record errored a second
            // time, so one failed auto-resume left two `[error: …]` notes on the
            // task the next relaunch feeds back to the runtime.
            return Err(super::manager::ManagedError::AutoResumeRecorded(msg));
        }
        Ok(record)
    }

    /// Refuse an automatic resume the counter does not allow (#14317).
    ///
    /// Why: the refusal must be visible where the breaker already reports its
    /// parking, and must never mark a session errored for a fault in the
    /// counter file, so that repairing the file restarts automatic resume.
    /// What: asks [`ResumeBreakerStore::auto_resume_check`] at `now`. An
    /// unreadable file warns its alert on the park target and refuses. A used
    /// total parks a `Stopped` record as `ResumeFlapping`, warns, and refuses.
    /// Either refusal is `ManagedError::AutoResumeRefused`.
    /// Test: `a_sixth_resume_is_refused_after_boot_reconcile`,
    /// `a_refused_auto_resume_names_the_counter_file_and_the_hand_resume_command`.
    async fn auto_resume_budget(
        &self,
        id: &ManagedSessionId,
        now: DateTime<Utc>,
    ) -> Result<(), super::manager::ManagedError> {
        let check = self
            .resume_breaker
            .write()
            .await
            .auto_resume_check(id, now)
            .await;
        let alert = match check {
            Ok(()) => return Ok(()),
            Err(AutoResumeRefusal::Unreadable(alert)) => alert,
            Err(AutoResumeRefusal::Exhausted { resumes }) => {
                if let Err(e) = self.park_stopped(id).await {
                    tracing::error!(id = %id, "could not park a session at its resume total: {e}");
                }
                format!(
                    "auto-resume parked (#14317): this session had {resumes} automatic resumes \
                     in 24 h. Resume it by hand once the cause is fixed: `tm session resume {id}`"
                )
            }
        };
        warn!(target: PARK_TARGET, id = %id, "{alert}");
        Err(super::manager::ManagedError::AutoResumeRefused(alert))
    }

    /// Set a `Stopped` record's cause to `ResumeFlapping` (#14317).
    async fn park_stopped(
        &self,
        id: &ManagedSessionId,
    ) -> Result<(), super::manager::ManagedError> {
        let mut store = self.store.write().await;
        let mut record = store.get(id).await?;
        if record.state == super::record::ManagedSessionState::Stopped {
            record.stop_cause = Some(super::record::StopCause::ResumeFlapping);
            store.upsert(record).await?;
        }
        Ok(())
    }

    /// Resume a session on behalf of an OPERATOR, forgiving the flap streak.
    ///
    /// What: [`super::SessionManager::resume`] calls this after its shared body;
    /// see that method's doc for the resume contract itself.
    /// Test: `an_operator_resume_forgives_the_streak`.
    pub(crate) async fn note_operator_resume(&self, id: &ManagedSessionId) {
        self.resume_breaker
            .write()
            .await
            .note_operator_resume(id)
            .await;
    }

    /// Decide the `stop_cause` one runtime-exit stop earns.
    ///
    /// Why: this is where the breaker actually trips, and the only place a
    /// [`BreakerVerdict`] becomes a persisted decision — so the log line and the
    /// recorded cause cannot disagree about what happened.
    /// What: records the death against this session's counter, then maps the
    /// verdict. `Park` warns and returns
    /// [`StopCause::ResumeFlapping`](super::record::StopCause::ResumeFlapping),
    /// and so does `Exhausted` (#14317, a used total);
    /// `Counting` and `Reset` both return
    /// [`StopCause::Unexpected`](super::record::StopCause::Unexpected), which is
    /// the pre-#6568 behavior. Inside the boot grace window (#10356) it records
    /// nothing and returns `Unexpected`.
    /// Test: `the_supervisor_parks_a_flapping_session_after_k_cycles`,
    /// `a_session_that_dies_slowly_is_never_parked`,
    /// `deaths_inside_the_boot_grace_are_not_counted`,
    /// `a_flapper_is_still_parked_after_the_grace_window`,
    /// `slow_deaths_are_parked_after_five_auto_resumes`.
    pub(crate) async fn runtime_exit_stop_cause(
        &self,
        id: &ManagedSessionId,
        tmux_name: &str,
    ) -> super::record::StopCause {
        use super::record::StopCause;
        // #10356 (owner ruling D73): a death inside the boot grace window is
        // part of the cold-start storm, not a flap. It neither counts nor resets.
        if self.in_resume_boot_grace().await {
            tracing::debug!(
                id = %id,
                name = %tmux_name,
                grace_secs = self.resume_breaker_cfg.boot_grace.as_secs(),
                "runtime-reap: runtime exit inside the boot grace window; not counted (#10356)"
            );
            return StopCause::Unexpected;
        }
        let verdict = self
            .resume_breaker
            .write()
            .await
            .record_death(id, &self.resume_breaker_cfg, Utc::now())
            .await;
        match verdict {
            BreakerVerdict::Park { consecutive } => {
                warn!(
                    id = %id,
                    name = %tmux_name,
                    consecutive,
                    window_secs = self.resume_breaker_cfg.flap_window.as_secs(),
                    "runtime-reap: parking auto-resume — this session's runtime exited within the \
                     flap window of its own auto-resume {consecutive} times in a row (#6568). \
                     Resume it by hand once the cause is fixed; that clears the park"
                );
                StopCause::ResumeFlapping
            }
            // #14317: a slow death after the session used its total.
            BreakerVerdict::Exhausted { resumes } => {
                warn!(
                    target: PARK_TARGET,
                    id = %id,
                    name = %tmux_name,
                    resumes,
                    "runtime-reap: parking auto-resume — this session's runtime exited after \
                     {resumes} automatic resumes in 24 h (#14317). Resume it by hand once the \
                     cause is fixed: `tm session resume {id}`"
                );
                StopCause::ResumeFlapping
            }
            BreakerVerdict::Counting { consecutive } => {
                tracing::debug!(
                    id = %id,
                    name = %tmux_name,
                    consecutive,
                    threshold = self.resume_breaker_cfg.max_consecutive,
                    "runtime-reap: auto-resume flap streak (#6568)"
                );
                StopCause::Unexpected
            }
            BreakerVerdict::Reset => StopCause::Unexpected,
        }
    }

    /// Whether this manager is still inside its breaker boot grace (#10356).
    ///
    /// Why: the reaper must not count a cold-start death, and the daemon's
    /// parked-sessions notice must wait until the window closes, so both read
    /// one clock.
    /// What: true while less than `resume_breaker_cfg.boot_grace` has passed
    /// since the manager opened its breaker store.
    /// Test: `deaths_inside_the_boot_grace_are_not_counted`,
    /// `the_park_notice_waits_for_the_grace_window_and_fires_once`.
    pub async fn in_resume_boot_grace(&self) -> bool {
        self.resume_breaker
            .read()
            .await
            .in_boot_grace(self.resume_breaker_cfg.boot_grace)
    }

    /// End the boot grace window now, for a test (#10356).
    #[cfg(test)]
    pub(crate) async fn end_resume_boot_grace(&self) {
        let grace = self.resume_breaker_cfg.boot_grace;
        self.resume_breaker.write().await.backdate_boot(grace);
    }

    /// Override the breaker tunables on an already-built manager.
    ///
    /// Why: the policy is time-based, and a test that had to wait out a real
    /// 120-second window five times over is not a test anyone runs. This is the
    /// seam that lets the flap be reproduced in milliseconds.
    /// What: replaces `resume_breaker_cfg`. Production never calls it —
    /// `SessionManager::new` reads the environment.
    /// Test: `resume_breaker_tests.rs`.
    #[cfg(test)]
    pub(crate) fn set_resume_breaker_config(&mut self, cfg: ResumeBreakerConfig) {
        self.resume_breaker_cfg = cfg;
    }
}
