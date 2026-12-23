//! #12718: the wall time of each stage of one harness rebuild, logged as
//! one line.
//!
//! Why: #12718 judges the Live build's time under load on the server's own
//! numbers; one line per completed rebuild says which stage took the time.
//! What: a [`StageTimer`] adds up the clock time of each [`Stage`] it wraps.
//! [`StageTimer::finish`] closes the total and returns a [`Timing`], whose
//! [`Timing::line`] reads
//! `harness rebuild kind=<kind> total_ms=N store_ms=N tmux_ms=N inbox_ms=N
//! name_dirs_ms=N agents_ms=N docs_ms=N archctx_ms=N il_ms=N rest_ms=N`.
//! Every line carries every key, in [`Stage::ALL`] order. A stage that did
//! not run in this build is `skip`, never `0`: the docs scan in the fast
//! build or while another build holds it, the `il` view outside the fleet
//! build, the five harness stages in the fleet build. `rest_ms` is the total
//! less the stages, so the stage values plus `rest_ms` equal `total_ms`.
//! Durations truncate to whole milliseconds, so the stage sum never passes
//! the total. The timer reads only the clock it is given: no lock, no
//! thread, no file, and nothing in it fails.
//! Test: `stage_timer_parts_sum_to_total`, `harness_timing_names_every_stage_once`,
//! `harness_timing_fast_build_skips_docs`.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

/// One timed part of a rebuild.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    /// The store reads: `sessions`, `items`, `goals`, `meta/settings`.
    Store,
    /// The tmux session query.
    Tmux,
    /// The inbox reads: live, feed, messages, relays, `events.jsonl` tail.
    Inbox,
    /// `name_dirs`: the transcript dirs of unplaced sessions.
    NameDirs,
    /// `collect_agents`: the subagent scan.
    Agents,
    /// `DocScan::collect`: the modified-docs scan.
    Docs,
    /// `architect_ctx`: the Architect band view.
    ArchCtx,
    /// `fleet_il`: the fleet cards' IL view.
    Il,
}

impl Stage {
    /// Every stage, in the line's order.
    pub(crate) const ALL: [Stage; 8] = [
        Stage::Store,
        Stage::Tmux,
        Stage::Inbox,
        Stage::NameDirs,
        Stage::Agents,
        Stage::Docs,
        Stage::ArchCtx,
        Stage::Il,
    ];

    /// The stage's key in the line.
    pub(crate) fn key(self) -> &'static str {
        match self {
            Stage::Store => "store_ms",
            Stage::Tmux => "tmux_ms",
            Stage::Inbox => "inbox_ms",
            Stage::NameDirs => "name_dirs_ms",
            Stage::Agents => "agents_ms",
            Stage::Docs => "docs_ms",
            Stage::ArchCtx => "archctx_ms",
            Stage::Il => "il_ms",
        }
    }
}

/// The time spent per stage of one rebuild, on an injected clock.
pub(crate) struct StageTimer<'c> {
    clock: &'c dyn Fn() -> Instant,
    start: Instant,
    spent: [Option<Duration>; 8],
}

impl<'c> StageTimer<'c> {
    /// A timer on `clock`, its total starting now.
    pub(crate) fn new(clock: &'c dyn Fn() -> Instant) -> Self {
        Self {
            clock,
            start: clock(),
            spent: [None; 8],
        }
    }

    /// A timer on the monotonic wall clock.
    pub(crate) fn wall() -> StageTimer<'static> {
        static WALL: fn() -> Instant = Instant::now;
        StageTimer::new(&WALL)
    }

    /// Runs `f`, adding its clock time to `stage`. Calls must not nest.
    pub(crate) fn time<T>(&mut self, stage: Stage, f: impl FnOnce() -> T) -> T {
        let a = (self.clock)();
        let out = f();
        let d = (self.clock)().saturating_duration_since(a);
        let slot = &mut self.spent[stage as usize];
        *slot = Some(slot.unwrap_or_default().saturating_add(d));
        out
    }

    /// The record of a rebuild of `kind` that ends now.
    pub(crate) fn finish(&self, kind: &'static str) -> Timing {
        let total_ms = (self.clock)()
            .saturating_duration_since(self.start)
            .as_millis();
        let stages = self.spent.map(|d| d.map(|d| d.as_millis()));
        let sum: u128 = stages.iter().flatten().sum();
        Timing {
            kind,
            total_ms,
            stages,
            rest_ms: total_ms.saturating_sub(sum),
        }
    }
}

/// One completed rebuild's timing; see the module doc.
#[derive(Debug)]
pub(crate) struct Timing {
    /// `harness`, `harness_fast` or `fleet`.
    pub(crate) kind: &'static str,
    /// Whole build, in ms.
    pub(crate) total_ms: u128,
    /// Per [`Stage::ALL`] entry: ms, or `None` when it did not run.
    pub(crate) stages: [Option<u128>; 8],
    /// `total_ms` less the stages.
    pub(crate) rest_ms: u128,
}

impl Timing {
    /// The log line.
    pub(crate) fn line(&self) -> String {
        let mut out = format!(
            "harness rebuild kind={} total_ms={}",
            self.kind, self.total_ms
        );
        for (st, ms) in Stage::ALL.iter().zip(self.stages) {
            // Writing to a String cannot fail.
            let _ = match ms {
                Some(ms) => write!(out, " {}={ms}", st.key()),
                None => write!(out, " {}=skip", st.key()),
            };
        }
        let _ = write!(out, " rest_ms={}", self.rest_ms);
        out
    }

    /// Writes [`Timing::line`] at `info`.
    pub(crate) fn log(&self) {
        tracing::info!("{}", self.line());
    }
}

/// A test clock that moves `step` ms on every read: no sleep, no real time.
#[cfg(test)]
pub(crate) fn stepping(step: u64) -> impl Fn() -> Instant {
    let base = Instant::now();
    let n = std::cell::Cell::new(0u64);
    move || {
        n.set(n.get() + 1);
        base + Duration::from_millis(n.get() * step)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_timer_parts_sum_to_total() {
        let clock = stepping(5);
        let mut t = StageTimer::new(&clock);
        t.time(Stage::Store, || ());
        t.time(Stage::Store, || ());
        t.time(Stage::ArchCtx, || ());
        let r = t.finish("fleet");
        // Reads: start 5, store 10..15 and 20..25, archctx 30..35, end 40.
        assert_eq!(r.total_ms, 35);
        assert_eq!(r.stages[Stage::Store as usize], Some(10));
        assert_eq!(r.stages[Stage::ArchCtx as usize], Some(5));
        assert_eq!(r.stages[Stage::Docs as usize], None);
        assert_eq!(r.rest_ms, 20);
        assert_eq!(
            r.line(),
            "harness rebuild kind=fleet total_ms=35 store_ms=10 tmux_ms=skip inbox_ms=skip \
             name_dirs_ms=skip agents_ms=skip docs_ms=skip archctx_ms=5 il_ms=skip rest_ms=20"
        );
    }
}
