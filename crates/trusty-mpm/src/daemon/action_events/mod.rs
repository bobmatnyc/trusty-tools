//! Hook events onto the trusty-events bus as `ActionEvent`s (#6849).
//!
//! Why: DOC-73 §3.4 makes trusty-mpm a producer on the one event bus
//! (ADR-0065), and the dashboard tree needs tm's hooks as typed actions with
//! a `parent_id` chain. The bus must never block, fail or slow a hook (§4.1,
//! the non-blocking invariant).
//! What: [`ActionEvents`] is the daemon's optional producer, a field on
//! `DaemonState`; `push_hook_event`, the one point every hook record passes,
//! calls [`ActionEvents::publish`]. Publishing projects the record
//! ([`projection::Threader`]) and buffers the result in a `PushClient`
//! (bounded by count and bytes, overflow counted) — no I/O on the hook path.
//! #9167: a relay record also yields `message` events ([`message`]), which
//! ride the same buffer, flush and failure handling. #9167 PR2: each hook
//! record also marks its session's transcript due ([`received`]); the flush
//! task reads due transcripts off the hook path and buffers one `received`
//! `message` event per cross-session message that arrived.
//! #9167 AC5: [`inject`] records each text the session manager types into
//! a pane, on the same buffer.
//! [`start`] attaches a publisher and its flush task at serve start;
//! [`ActionEvents::shutdown`], called from both exit paths, ends the task,
//! reads every tracked transcript once more, and runs one final flush, all within
//! [`FINAL_FLUSH_BUDGET`]. #10412: what the bus does not take is written to
//! the [`spool`], and the next start buffers it again.
//! #10906: [`registry_resolver`] names each session's registry `project_key`,
//! once per session, on a blocking thread off the hook path; every event the
//! session projects after the answer lands carries it.
//! Test: `tests.rs` (socket level), `projection_tests.rs` (pure),
//! `spool_tests.rs` (stop and restart).
//!
//! # Spec References
//! - [`SPEC-UNIDASH-04~draft`](docs/specs/DOC-73-unified-mpm-code-agents-dashboard.md#SPEC-UNIDASH-04~draft)

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use trusty_common::control_bus::{
    DEFAULT_PUSH_BUFFER_CAPACITY, HarnessEvent, PushClient, PushFlushOutcome,
};

use crate::core::hook::HookEventRecord;
use crate::daemon::DaemonState;
use crate::session_manager::inject_record::InjectRecorder;

// #9167 AC5: each delivered inject, on the same buffer.
pub mod inject;
// #9167: inter-session messages, projected beside the actions.
pub mod message;
pub mod projection;
// #9167 PR2: the receiving side of a cross-session message.
pub mod received;
mod replayed;
// #10412: the once-only settle at stop.
mod settle;
pub use settle::Settled;
// #10412: what the bus did not take at stop, replayed on the next start.
pub mod spool;
pub mod tmux_send;

/// How often the flush task drains the buffer (as #9078's producer).
pub const DEFAULT_FLUSH_INTERVAL: Duration = Duration::from_secs(1);

/// The most the exit path waits on the bus.
pub const FINAL_FLUSH_BUDGET: Duration = Duration::from_secs(1);

/// The most tm's SIGTERM handler waits on the bus before `process::exit`
/// (#6849 fix round). Kept small because that wait delays the exit that
/// races the serve drain's pane shutdown (#6288); see [`before_signal_exit`].
pub const SIGNAL_FLUSH_BUDGET: Duration = Duration::from_millis(200);

/// Project lookups running at once (#10906). A stale mount can hold each
/// one for minutes; past this, a session's lookup waits for its next hook
/// instead of taking another thread from the blocking pool.
pub const MAX_LOOKUPS_IN_FLIGHT: usize = 16;

/// At most one "events dropped" warning per this window.
const DROP_WARN_EVERY: Duration = Duration::from_secs(60);

/// The daemon's optional producer: empty until [`start`] attaches one.
///
/// Why: a `DaemonState` built by a test, or by a daemon isolated from the
/// host, must push nowhere; only the serving daemon dials a bus. The flush
/// task lives here too, so every exit path — the serve drain and the
/// binary's signal handler, which exits first (#6288) — can end it.
/// What: a set-once publisher slot and the flush task's handle.
/// [`Self::publish`] is a no-op while the slot is empty.
/// Test: `an_unresolvable_bus_still_ingests_hooks_6849`,
/// `shutdown_runs_the_final_flush_once_6849`.
#[derive(Default)]
pub struct ActionEvents {
    publisher: OnceLock<Arc<ActionPublisher>>,
    /// The inject recorder the session manager takes when it is built (#9167).
    inject_recorder: OnceLock<Arc<dyn InjectRecorder>>,
    flush_task: parking_lot::Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// #12049: events the daemon itself emitted, for `tm events`.
    daemon_events: parking_lot::Mutex<VecDeque<HarnessEvent>>,
}

/// The most daemon-emitted events [`ActionEvents`] keeps for `tm events`.
pub const DAEMON_EVENT_LIMIT: usize = 256;

impl std::fmt::Debug for ActionEvents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActionEvents")
            .field("attached", &self.publisher.get().is_some())
            .finish()
    }
}

impl ActionEvents {
    /// Project and buffer `record` when a publisher is attached.
    pub fn publish(&self, record: &HookEventRecord) {
        if let Some(publisher) = self.publisher.get() {
            publisher.publish(record);
        }
    }

    /// Attach `publisher`; `false` when one is already attached.
    pub fn attach(&self, publisher: Arc<ActionPublisher>) -> bool {
        self.publisher.set(publisher).is_ok()
    }

    /// The attached publisher, if any.
    pub fn publisher(&self) -> Option<&Arc<ActionPublisher>> {
        self.publisher.get()
    }

    /// Keep `event`, one the daemon emitted, in a bounded ring (#12049).
    ///
    /// Why: `tm events` read only the hook ring, so a `ci_transition` the PR
    /// watch handed to the bus or its spool was never readable there.
    /// What: appends, dropping the oldest past [`DAEMON_EVENT_LIMIT`].
    /// Test: `a_watch_transition_is_readable_where_tm_events_reads_12049`.
    pub fn remember_daemon_event(&self, event: HarnessEvent) {
        let mut ring = self.daemon_events.lock();
        if ring.len() >= DAEMON_EVENT_LIMIT {
            ring.pop_front();
        }
        ring.push_back(event);
    }

    /// The daemon-emitted events kept, oldest first (#12049).
    pub fn recent_daemon_events(&self) -> Vec<HarnessEvent> {
        self.daemon_events.lock().iter().cloned().collect()
    }

    /// Keep `recorder` for the session manager; `false` when one is kept.
    pub fn set_inject_recorder(&self, recorder: Arc<dyn InjectRecorder>) -> bool {
        self.inject_recorder.set(recorder).is_ok()
    }

    /// The recorder the session manager is to take, if one was set.
    pub fn inject_recorder(&self) -> Option<&Arc<dyn InjectRecorder>> {
        self.inject_recorder.get()
    }

    /// End the flush task, then run the final flush within
    /// [`FINAL_FLUSH_BUDGET`]. Idempotent; the serve drain's call.
    ///
    /// Test: `shutdown_runs_the_final_flush_once_6849`.
    pub async fn shutdown(&self) -> Settled {
        self.shutdown_within(FINAL_FLUSH_BUDGET).await
    }

    /// End the flush task, then run the final flush within `budget`.
    ///
    /// Why: tm's SIGTERM handler exits the process before
    /// `serve_with_shutdown`'s drain runs (#6288), so both exit paths flush;
    /// whichever runs first delivers. The signal path passes the shorter
    /// [`SIGNAL_FLUSH_BUDGET`].
    /// What: aborts and joins the flush task (an aborted write re-queues its
    /// frame), runs one last transcript scan within half of `budget`, then
    /// [`ActionPublisher::final_flush_within`] in what is left. The whole
    /// call is cut off at `budget`. A second call finds no task, and its
    /// scan finds reading closed.
    /// #10412: returns where the buffered events went; the final flush
    /// spools what the bus did not take, and logs any loss with a count.
    /// Test: `shutdown_runs_the_final_flush_once_6849`,
    /// `the_signal_path_flush_returns_within_its_budget_6849`,
    /// `an_arrival_unread_at_shutdown_is_sent_exactly_once_9167`,
    /// `events_buffered_at_shutdown_with_the_bus_down_are_spooled_10412`.
    pub async fn shutdown_within(&self, budget: Duration) -> Settled {
        let deadline = tokio::time::Instant::now() + budget;
        let task = self.flush_task.lock().take();
        let publisher = self.publisher.get();
        let before = async {
            if let Some(task) = task {
                task.abort();
                let _ = task.await;
            }
            if let Some(publisher) = publisher {
                // #9167: arrivals pending at shutdown; the flush keeps half.
                publisher.last_scan_within(budget / 2).await;
            }
        };
        // The scan keeps half; a hung join must still leave the spool time.
        if tokio::time::timeout(budget * 3 / 4, before).await.is_err() {
            tracing::warn!("action events: shutdown's flush-task join outlived its budget");
        }
        // #10412: bounded on its own, so its loss count is always logged.
        match publisher {
            Some(publisher) => {
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                publisher.final_flush_within(left).await
            }
            None => Settled::default(),
        }
    }
}

/// The push buffer's byte budget: 8 MiB, the `PushClient` default.
///
/// #10467: named here because the replay claims no more than the buffer
/// holds ([`spool::Budget`]), and trusty-common does not export its default.
const BUFFER_BYTES: u64 = 8 * 1024 * 1024;

/// One buffered `PushClient` plus the projection state.
///
/// Why: one per daemon, shared behind an `Arc` by the hook path and the flush
/// task, as the `PushClient` contract asks.
/// What: `publish` projects under a short lock and buffers; `seq` is this
/// process's counter (the bus restamps it, DOC-73 §4.3).
/// Test: `hook_events_reach_the_bus_with_a_parent_chain_6849`.
pub struct ActionPublisher {
    client: PushClient,
    // #10906: shared with the project lookups, which settle off the hook path.
    threader: Arc<parking_lot::Mutex<projection::Threader>>,
    seq: AtomicU64,
    /// #10906: project lookups still running, at most [`MAX_LOOKUPS_IN_FLIGHT`].
    lookups: Arc<AtomicUsize>,
    flush_interval: Duration,
    /// Transcript read positions for received messages (#9167).
    received: parking_lot::Mutex<received::Tails>,
    /// Held across one transcript scan, so two scans never race an offset.
    scanning: parking_lot::Mutex<()>,
    /// #10412: where the final flush puts what the bus did not take.
    spool: Option<PathBuf>,
    /// #10412: the once-only settle and the closed buffer ([`settle`]).
    settle: settle::SettleState,
    /// #10467: replayed spool files, held until their events are written.
    replayed: replayed::Replayed,
    /// #10467: the buffer's room, which bounds what a replay claims.
    budget: spool::Budget,
}

impl ActionPublisher {
    /// A publisher dialling `socket`, showing paths relative to `$HOME`.
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self::with_buffer(socket, DEFAULT_PUSH_BUFFER_CAPACITY, BUFFER_BYTES)
    }

    /// A publisher whose buffer holds `events` frames and `bytes` bytes.
    ///
    /// #10467: the replay budget is half of each limit.
    pub fn with_buffer(socket: impl Into<PathBuf>, events: usize, bytes: u64) -> Self {
        Self {
            client: PushClient::with_limits(socket, events, bytes),
            threader: Arc::new(parking_lot::Mutex::new(projection::Threader::new(
                dirs::home_dir(),
            ))),
            seq: AtomicU64::new(0),
            lookups: Arc::default(),
            flush_interval: DEFAULT_FLUSH_INTERVAL,
            received: parking_lot::Mutex::default(),
            scanning: parking_lot::Mutex::new(()),
            spool: None,
            settle: settle::SettleState::default(),
            replayed: replayed::Replayed::default(),
            // #10467: half the buffer, so hooks before the first flush
            // fit beside the replay instead of evicting it.
            budget: spool::Budget {
                events: (events / 2).max(1),
                bytes: (bytes / 2).max(1),
            },
        }
    }

    /// Spool undelivered events in `dir` at shutdown (#10412).
    pub fn with_spool(mut self, dir: Option<PathBuf>) -> Self {
        self.spool = dir;
        self
    }

    /// Show paths outside a session's `cwd` relative to `home`.
    pub fn with_home(self, home: Option<PathBuf>) -> Self {
        let mut threader = self.threader.lock();
        let bodies = threader.message_bodies();
        let resolver = threader.project_resolver();
        *threader = projection::Threader::new(home);
        threader.set_message_bodies(bodies);
        threader.set_project_resolver(resolver);
        drop(threader);
        self
    }

    /// Name each session's project with `resolver` (#10906).
    pub fn with_project_resolver(self, resolver: projection::ProjectResolver) -> Self {
        self.threader.lock().set_project_resolver(Some(resolver));
        self
    }

    /// Carry the credential-scanned body on `message` events (#9167).
    pub fn with_message_bodies(self, on: bool) -> Self {
        self.threader.lock().set_message_bodies(on);
        self
    }

    /// Replace the flush task's interval.
    pub fn with_flush_interval(mut self, every: Duration) -> Self {
        self.flush_interval = every;
        self
    }

    /// Project `record` and buffer its events; never does I/O.
    ///
    /// Why: this runs on the hook path, which must not wait on the bus.
    /// What: projection and `PushClient::send` under one lock, so `seq`
    /// follows emission order and a parent is buffered before its child.
    /// #10906: a session's project lookup is queued here and run by
    /// [`Self::spawn_lookup`] after the lock drops, so neither this call nor
    /// any other holder of the lock waits on the resolver's disk reads.
    /// Test: `ten_thousand_hooks_with_no_bus_are_fast_and_bounded_6849`,
    /// `a_stalled_bus_never_slows_hook_ingest_6849`,
    /// `a_slow_project_lookup_never_holds_the_hook_path_10906`.
    pub fn publish(&self, record: &HookEventRecord) {
        let mut threader = self.threader.lock();
        for mut event in threader.project(record) {
            event.seq = self.seq.fetch_add(1, Ordering::Relaxed);
            self.buffer(event);
        }
        let lookups = threader.take_lookups();
        drop(threader);
        for lookup in lookups {
            self.spawn_lookup(lookup);
        }
        // #9167: no I/O here; the flush task reads the transcript.
        self.received.lock().note(record);
    }

    /// Run `lookup` on a blocking thread and settle its answer (#10906).
    ///
    /// Why: the resolver reads the disk, and the hook path must not wait on
    /// it, nor hold the lock `delivered`, `publish_event` and the transcript
    /// scan share.
    /// What: on tokio's blocking pool when a runtime is current, else on a
    /// named std thread. The thread takes the lock only to store the answer.
    /// At [`MAX_LOOKUPS_IN_FLIGHT`] the lookup is requeued for the session's
    /// next hook, so stuck lookups cannot drain the blocking pool.
    /// Test: `a_slow_project_lookup_never_holds_the_hook_path_10906`.
    fn spawn_lookup(&self, lookup: projection::Lookup) {
        if self.lookups.fetch_add(1, Ordering::SeqCst) >= MAX_LOOKUPS_IN_FLIGHT {
            self.lookups.fetch_sub(1, Ordering::SeqCst);
            tracing::debug!("action events: project lookups saturated; retrying on the next hook");
            self.threader.lock().requeue(&lookup);
            return;
        }
        let threader = Arc::clone(&self.threader);
        // #11040: the guard releases the slot on success, error and resolver panic.
        let slot = LookupSlot(Arc::clone(&self.lookups));
        let run = move || {
            let _slot = slot;
            let project = lookup.resolve();
            threader.lock().settle(&lookup, project);
        };
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            drop(rt.spawn_blocking(run));
        } else if let Err(e) = std::thread::Builder::new()
            .name("tm-project-lookup".into())
            .spawn(run)
        {
            // The closure, its lookup and its slot guard are gone; the session
            // stays unattributed and the slot is already released.
            tracing::warn!(error = %e, "action events: project lookup thread did not start");
        }
    }
}

/// One in-flight project lookup slot, released on drop (#11040).
///
/// Why: a resolver panic unwinds past any decrement written after `resolve()`.
/// What: holds the publisher's lookup counter and decrements it once on drop.
/// Test: `a_panicking_project_lookup_releases_its_slot_11040`.
struct LookupSlot(Arc<AtomicUsize>);

impl Drop for LookupSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl ActionPublisher {
    /// Wait until no project lookup is running, at most 10 s (#10906 tests).
    #[cfg(test)]
    pub(crate) async fn lookups_settled(&self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.lookups.load(Ordering::SeqCst) > 0 {
            assert!(Instant::now() < deadline, "project lookups still running");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Buffer one already-built `event`; never does I/O (#10362).
    ///
    /// What: stamps `seq` under the projection lock, as `publish` does, so
    /// `seq` follows buffer order, then hands it to the push client.
    /// Test: `the_park_event_reaches_the_bus_once_across_ticks_10362`.
    pub fn publish_event(&self, event: trusty_common::control_bus::HarnessEvent) {
        self.try_publish_event(event);
    }

    /// [`Self::publish_event`], answering whether the event was buffered.
    ///
    /// #12049: `false` once the stop settled the buffer, so a caller that
    /// advances state on delivery (the PR watch) can refuse to advance.
    /// Test: `a_late_publish_is_an_emit_error_and_records_nothing_12049`.
    pub fn try_publish_event(&self, mut event: trusty_common::control_bus::HarnessEvent) -> bool {
        let _order = self.threader.lock();
        event.seq = self.seq.fetch_add(1, Ordering::Relaxed);
        self.buffer(event)
    }

    /// Buffer a `received` event per cross-session message that reached a
    /// due transcript; returns how many (#9167 PR2).
    ///
    /// Why: the arrival is visible only in the receiving transcript, and
    /// reading it is file I/O, which the hook path must never do.
    /// What: runs `scan_received` on the blocking pool. A failed
    /// read is logged at debug and retried on the session's next hook.
    /// Test: `a_received_message_is_one_received_event_with_no_body_9167`,
    /// `n_messages_between_two_sessions_are_n_sent_and_n_received_9167`.
    pub async fn collect_received(self: &Arc<Self>) -> usize {
        let me = Arc::clone(self);
        match tokio::task::spawn_blocking(move || me.scan_received()).await {
            Ok(found) => found,
            Err(e) => {
                tracing::warn!(error = %e, "action events: transcript scan did not finish");
                0
            }
        }
    }

    /// [`Self::collect_received`]'s blocking body.
    fn scan_received(&self) -> usize {
        let _one_scan = self.scanning.lock();
        let jobs = self.received.lock().take_due();
        self.scan_jobs(jobs)
    }

    /// Read `jobs` and buffer their arrivals; returns how many.
    ///
    /// Why: a scan the shutdown abort left running on the blocking pool can
    /// finish after the final flush began; its events would then be lost
    /// while its offsets moved past them (#9167).
    /// What: each job's offset advance and event buffering happen under one
    /// `received` lock, and stop for good once [`received::Tails::close`]
    /// has run, so no offset passes an event that missed the final flush.
    /// Test: `a_scan_that_outlives_shutdown_buffers_nothing_9167`.
    fn scan_jobs(&self, jobs: Vec<received::Job>) -> usize {
        let mut found = 0;
        for job in jobs {
            let mut scan = match received::read(&job) {
                Ok(scan) => scan,
                Err(e) => {
                    tracing::debug!(error = %e, path = %job.path.display(), "action events: transcript unreadable");
                    continue;
                }
            };
            let (bodies, root, project) = {
                let threader = self.threader.lock();
                (
                    threader.message_bodies(),
                    threader.root_of(&job.session),
                    // #10906: the receiving session's project, from memory.
                    threader.project_of(&job.session),
                )
            };
            let events = received::events(
                job.session,
                std::mem::take(&mut scan.arrivals),
                bodies,
                root,
            );
            let mut tails = self.received.lock();
            if !tails.finish(&job, &scan) {
                break;
            }
            for mut event in events {
                event.seq = self.seq.fetch_add(1, Ordering::Relaxed);
                event.project.clone_from(&project);
                self.buffer(event);
                found += 1;
            }
        }
        found
    }

    /// Shutdown's last transcript read, then close reading (#9167).
    ///
    /// Why: an arrival still unread at shutdown would otherwise be lost, and
    /// a restart never counts it, because `since` excludes it.
    /// What: marks every tracked transcript due and runs one
    /// [`Self::collect_received`] cut off at `budget`; it waits on any scan
    /// already running, so that scan's events are buffered first. Then
    /// [`received::Tails::close`], so nothing is buffered after this returns.
    /// Test: `an_arrival_unread_at_shutdown_is_sent_exactly_once_9167`.
    async fn last_scan_within(self: &Arc<Self>, budget: Duration) {
        self.received.lock().mark_all_due();
        if tokio::time::timeout(budget, self.collect_received())
            .await
            .is_err()
        {
            tracing::warn!("action events: shutdown transcript scan outlived its budget");
        }
        self.received.lock().close();
    }

    /// Drain the buffer to the bus once (the only call that does I/O).
    ///
    /// #10467: through [`Self::flush_counted`], so a replayed spool file
    /// goes only once its events are written.
    pub async fn flush(&self) -> PushFlushOutcome {
        self.flush_counted().await
    }

    /// Events waiting for a flush.
    pub fn buffered_len(&self) -> usize {
        self.client.buffered_len()
    }

    /// Events lost to buffer overflow since start.
    pub fn dropped(&self) -> u64 {
        self.client.dropped()
    }

    /// Drain at once, then once per interval until aborted. A slow flush
    /// delays the next tick rather than stacking; no connection is held
    /// between flushes.
    ///
    /// Test: `a_capacity_spool_file_retires_after_a_hook_and_the_deferred_file_follows_10467`.
    pub fn spawn_flush_task(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let me = Arc::clone(self);
        tokio::spawn(async move {
            let every = me.flush_interval;
            // #10467: the first tick is immediate, so a replay goes out
            // before hooks can evict it from the buffer.
            let mut tick = tokio::time::interval_at(tokio::time::Instant::now(), every);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut health = FlushHealth::default();
            loop {
                tick.tick().await;
                // #9167: received messages ride the same flush.
                me.collect_received().await;
                // #10467: counted, so delivered replay files are retired.
                let outcome = me.flush_counted().await;
                health.report(&outcome, me.client.dropped(), Instant::now());
            }
        })
    }
}

/// Rate-limits what the flush task says about the bus.
///
/// Why: a bus down for an hour must cost one warning, not 3,600, and
/// overflow must be visible without flooding the log (DOC-73 §4.2).
/// What: warns once when the bus becomes unreachable, logs once when it
/// recovers, and warns about a grown drop count at most once per
/// [`DROP_WARN_EVERY`]. `report` returns what it logged.
/// Test: `flush_health_warns_once_per_outage_6849`.
#[derive(Default)]
pub(crate) struct FlushHealth {
    down: bool,
    dropped_seen: u64,
    last_drop_warn: Option<Instant>,
}

/// What [`FlushHealth::report`] logged.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Notice {
    Down,
    Recovered,
    Dropped(u64),
}

impl FlushHealth {
    pub(crate) fn report(
        &mut self,
        outcome: &PushFlushOutcome,
        dropped: u64,
        now: Instant,
    ) -> Vec<Notice> {
        let mut said = Vec::new();
        match (&outcome.error, self.down) {
            (Some(e), false) => {
                tracing::warn!(error = %e, "action events: trusty-events unreachable; buffering (bounded)");
                self.down = true;
                said.push(Notice::Down);
            }
            (None, true) if outcome.sent > 0 => {
                tracing::info!("action events: trusty-events reachable again");
                self.down = false;
                said.push(Notice::Recovered);
            }
            _ => {}
        }
        let due = self
            .last_drop_warn
            .is_none_or(|t| now.duration_since(t) >= DROP_WARN_EVERY);
        if dropped > self.dropped_seen && due {
            tracing::warn!(
                dropped,
                "action events: buffer overflowed; oldest events dropped"
            );
            self.dropped_seen = dropped;
            self.last_drop_warn = Some(now);
            said.push(Notice::Dropped(dropped));
        }
        said
    }
}

/// tm's SIGTERM handler steps before `process::exit`, in order.
///
/// Why: the handler's exit races the serve drain (#6288); every millisecond
/// spent here delays the exit, so the flush gets [`SIGNAL_FLUSH_BUDGET`], not
/// [`FINAL_FLUSH_BUDGET`]. The
/// lock file names a live daemon until the flush ends, so a spawner never
/// sees "no daemon" while this one still serves its socket.
/// What: [`ActionEvents::shutdown_within`] with [`SIGNAL_FLUSH_BUDGET`], then
/// `remove_lock`, then [`ActionEvents::report_late`].
/// Test: `the_signal_path_flush_returns_within_its_budget_6849`,
/// `the_signal_path_flushes_before_removing_the_lock_6849`,
/// `the_signal_path_logs_the_final_late_total_10412`.
pub async fn before_signal_exit(state: &DaemonState, remove_lock: impl FnOnce()) {
    state
        .action_events()
        .shutdown_within(SIGNAL_FLUSH_BUDGET)
        .await;
    remove_lock();
    // #10412: the late total, once, before `process::exit`.
    state.action_events().report_late();
}

/// Whether this daemon may dial a bus at all.
///
/// Why: `events_socket_path` follows the data dir, not `$HOME` or the
/// framework root. A daemon isolated by either of those (a test, a scratch
/// root) but sharing the host's data dir would push into the operator's bus.
/// What: `true` when the data dir is overridden (the bus is the sandbox's
/// own) or the daemon runs in the operator's real environment.
/// Test: `a_scratch_daemon_dials_no_host_bus_6849`.
pub fn bus_allowed(data_dir_overridden: bool, real_environment: bool) -> bool {
    data_dir_overridden || real_environment
}

/// Where [`start_at`] dials and spools (#10464).
///
/// Why: a test drives the production start on a scratch bus and data dir
/// without setting the process-global data-dir override.
pub struct StartAt {
    /// [`bus_allowed`]'s verdict.
    pub allowed: bool,
    /// The bus socket; called only when `allowed`.
    pub socket: Box<dyn FnOnce() -> anyhow::Result<PathBuf>>,
    /// The data dir the spool lives under; `Err` starts with no spool.
    pub data_dir: anyhow::Result<PathBuf>,
}

impl StartAt {
    /// This process's environment, `events_socket_path` and data dir.
    pub fn from_env(state: &DaemonState) -> Self {
        let overridden =
            std::env::var_os(trusty_common::DATA_DIR_OVERRIDE_ENV).is_some_and(|v| !v.is_empty());
        let real = crate::core::host_state_gate::host_state_access_for_root(state.framework_root())
            .is_allowed();
        Self {
            allowed: bus_allowed(overridden, real),
            socket: Box::new(trusty_common::control_bus::events_socket_path),
            data_dir: trusty_common::resolve_data_dir("trusty-mpm"),
        }
    }
}

/// The production [`projection::ProjectResolver`]: the registry project
/// whose checkout holds a session's `cwd` (#10906).
///
/// Why: the bus's `by_project` breakdown groups events by the registry
/// `project_key` (`owner/repo`, or `local:<uuid>`), the same key the mpm
/// pane groups by. Only the registry knows it.
/// What: [`trusty_common::resolve_project_root`] on `cwd`, mapped through
/// [`main_checkout_root`] when that root is a linked worktree, then
/// [`crate::project::registered_project_for_root_in`] against
/// `registry_dir`. All three read the disk, so it runs once per session. `None` for an unregistered cwd, an absent or unreadable
/// registry, or a worktree whose main checkout cannot be read. #10906: the
/// publisher runs it on a blocking thread, never on the hook path.
/// Test: `an_event_from_a_registered_project_carries_its_project_key_10906`,
/// `an_unresolvable_session_still_sends_its_events_unattributed_10906`,
/// `a_linked_worktree_session_carries_its_main_checkouts_project_key_10906`.
pub fn registry_resolver(registry_dir: PathBuf) -> projection::ProjectResolver {
    Arc::new(move |cwd| {
        let root = main_checkout_root(trusty_common::resolve_project_root(cwd));
        crate::project::registered_project_for_root_in(&registry_dir, &root).map(|p| p.project_key)
    })
}

/// The main checkout a linked worktree's `root` belongs to; `root` otherwise.
///
/// Why (#10906): the registry matches main-checkout paths only (#10530), so a
/// session working in a linked worktree would count as unattributed.
/// What: when `root/.git` is a FILE, defers to
/// [`trusty_common::palace_resolve::find_project_root`], which follows
/// `gitdir:` and the admin dir's `commondir` with file reads only — no git
/// process. A submodule, a `--separate-git-dir` checkout, or a broken pointer
/// keeps the worktree's own directory, which no registry entry matches.
/// Test: `a_linked_worktree_session_carries_its_main_checkouts_project_key_10906`,
/// `a_worktree_with_a_broken_gitdir_sends_its_events_unattributed_10906`.
fn main_checkout_root(root: PathBuf) -> PathBuf {
    if !root.join(".git").is_file() {
        return root;
    }
    trusty_common::palace_resolve::find_project_root(&root).unwrap_or(root)
}

/// [`start_at`] on [`StartAt::from_env`].
pub fn start(state: &DaemonState) -> bool {
    start_at(state, StartAt::from_env(state))
}

/// [`start_with_spool`] with the spool under `at.data_dir`.
///
/// Test: `sm_stdio_stop_spools_and_next_start_replays_10464`.
pub fn start_at(state: &DaemonState, at: StartAt) -> bool {
    // #10412: the spool follows the data dir, as the bus socket does.
    let spool = match at.data_dir {
        Ok(data_dir) => Some(spool::spool_dir(&data_dir)),
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "action events: no data dir; events undelivered at stop are lost");
            None
        }
    };
    start_with_spool(state, at.allowed, DEFAULT_FLUSH_INTERVAL, at.socket, spool)
}

/// The serve exit's settle: the bounded final flush, then `served` back.
///
/// Why: a dead accept loop returns its error without stopping the managed
/// sessions, so no later step logs the late total on that exit.
/// What: [`ActionEvents::shutdown`]; on `Err`, also
/// [`ActionEvents::report_late`]. The `Ok` path logs it after the sessions stop.
/// Test: `a_serve_error_still_logs_the_final_late_total_10464`.
pub async fn settle_serve_exit(
    state: &DaemonState,
    served: anyhow::Result<()>,
) -> anyhow::Result<()> {
    state.action_events().shutdown().await;
    if served.is_err() {
        // #10464: the error exit returns before the `Ok` path's late total.
        state.action_events().report_late();
    }
    served
}

/// [`start_with_spool`] with no spool: what the bus does not take at stop is
/// lost, and logged with a count.
pub fn start_with(
    state: &DaemonState,
    allowed: bool,
    flush_every: Duration,
    resolve: impl FnOnce() -> anyhow::Result<PathBuf>,
) -> bool {
    start_with_spool(state, allowed, flush_every, resolve, None)
}

/// Attach a publisher on `resolve`'s socket when `allowed`, and start its
/// flush task, draining every `flush_every`.
///
/// Why: a bus that is disallowed or cannot be resolved is a log line, never
/// a failed start (DOC-73 §4.1).
/// What: attaches nothing and returns `false` when `allowed` is false
/// (without calling `resolve`), when `resolve` fails, or when a publisher is
/// already attached; otherwise attaches one, keeps its flush task on
/// [`ActionEvents`] for [`ActionEvents::shutdown`], and returns `true`.
/// #10412: the publisher spools to `spool` at stop, and first buffers what
/// the last stop spooled there, before any hook can publish.
/// Test: `an_unresolvable_bus_still_ingests_hooks_6849`,
/// `a_scratch_daemon_dials_no_host_bus_6849`,
/// `shutdown_runs_the_final_flush_once_6849`,
/// `spooled_events_replay_on_the_next_start_exactly_once_10412`.
pub fn start_with_spool(
    state: &DaemonState,
    allowed: bool,
    flush_every: Duration,
    resolve: impl FnOnce() -> anyhow::Result<PathBuf>,
    spool: Option<PathBuf>,
) -> bool {
    if !allowed {
        tracing::debug!("action events: isolated daemon on the host data dir; no bus");
        return false;
    }
    match resolve() {
        Ok(socket) => {
            // #9167: message bodies only when the operator turned them on.
            let publisher = Arc::new(
                ActionPublisher::new(socket)
                    .with_flush_interval(flush_every)
                    .with_message_bodies(message::bodies_from_env())
                    .with_spool(spool)
                    // #10906: the daemon's own registry names each project.
                    .with_project_resolver(registry_resolver(
                        crate::project::registry_data_dir_under(state.framework_root()),
                    )),
            );
            let events = state.action_events();
            // #10412: held across check, replay and attach, so a second
            // start never claims a spool its publisher then fails to attach.
            let mut flush_task = events.flush_task.lock();
            if events.publisher().is_some() {
                return false;
            }
            publisher.replay_spool();
            if !events.attach(Arc::clone(&publisher)) {
                return false;
            }
            *flush_task = Some(publisher.spawn_flush_task());
            true
        }
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "action events: no trusty-events socket; events are off for this run");
            false
        }
    }
}

#[cfg(test)]
mod message_tests;
#[cfg(test)]
mod received_tests;
#[cfg(test)]
mod replayed_tests;
#[cfg(test)]
mod spool_prune_tests;
#[cfg(test)]
mod spool_tests;
#[cfg(test)]
mod tests;
