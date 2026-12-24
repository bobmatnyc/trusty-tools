//! Relaxed pairing rules of the parity join, each counted on its own (#11826
//! read B residuals).
//!
//! Why: read B left one-sided rows that are one event on both sides: an idle
//! episode one side folded and the other split after a slot overrun (each
//! side's head on a different screen hash), and a `ctx_main` crossing the
//! Python token watcher labelled `<project>:<sid8>` and bucketed with the PM
//! levels while Rust used the Architect's own. The Architect ruled that every
//! relaxed rule prints its own count and that strict numbers stay visible.
//! What: [`Relax`] switches the rules; [`pass`] runs one rule after the strict
//! passes and pairs one-to-one: a head pairs with a counterpart no pass has
//! paired (a folded event may serve once). [`idle_adjacent`] and
//! [`token_bucket`] are the rules; [`Relaxed`] carries each rule's count.
//! [`report`] keeps the strict counts (rules off) and the rows only a relaxed
//! rule matched, and [`summary`] prints strict and relaxed side by side.
//! Test: `idle_with_different_screen_hashes_pairs_only_when_relaxed`,
//! `lone_idle_head_stays_one_sided_when_relaxed`,
//! `relaxed_match_is_one_to_one`,
//! `token_bucket_pairs_the_architect_transcript_one_bucket_apart`,
//! `token_bucket_never_pairs_a_lone_fallback_row`,
//! `relaxed_summary_prints_strict_and_relaxed_side_by_side`.

use std::collections::BTreeSet;

use super::parity::Counts;
use super::parity_join::{
    Event, FALLBACK_CYCLES, IDENTITY_CYCLES, IDLE_EPOCH_TOLERANCE_S, Joined, idle_screen,
};
use super::parity_kind::{self, Unmatched};
use super::parity_pair::{LIVE_INTERVAL_S, is_fallback_label};
use super::shadow::EventKey;
use crate::poller::ctx_bar::ARCHITECT_SESSION;

/// The token watcher's PM `ctx_main` buckets (`token/state.rs` defaults).
pub const PM_BUCKETS: [i64; 4] = [200_000, 315_000, 350_000, 400_000];

/// Which relaxed rules the join applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Relax {
    /// [`idle_adjacent`].
    pub idle_adjacent: bool,
    /// [`token_bucket`].
    pub token_bucket: bool,
}

impl Relax {
    /// Every relaxed rule on: the verdict's numbers.
    pub const ALL: Self = Self {
        idle_adjacent: true,
        token_bucket: true,
    };
    /// Every relaxed rule off: the strict numbers.
    pub const NONE: Self = Self {
        idle_adjacent: false,
        token_bucket: false,
    };
}

/// What the relaxed rules did in one join.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Relaxed {
    /// Rows matched by [`idle_adjacent`].
    pub idle_adjacent: u64,
    /// Rows matched by [`token_bucket`].
    pub token_bucket: u64,
}

/// Seconds from `t` to `[from, to)`; 0 inside.
fn distance(t: i64, from: i64, to: i64) -> i64 {
    (from - t).max(t - to + 1).max(0)
}

/// The live time's distance from the shadow record window, and that
/// window's interval (the live poll interval for a record without one).
fn gap(s: &Event, l: &Event) -> (i64, i64) {
    let iv = if s.interval > 0 {
        s.interval
    } else {
        LIVE_INTERVAL_S
    };
    (distance(l.ts, s.ts, s.ts + s.interval.max(1)), iv)
}

/// R1: two idle heads of one session, since-epochs within
/// [`IDLE_EPOCH_TOLERANCE_S`], raised within [`FALLBACK_CYCLES`] polls of each
/// other, whatever their screen hash.
pub fn idle_adjacent(s: &Event, l: &Event) -> bool {
    let (Some((a, ea)), Some((b, eb))) = (
        s.key.as_ref().and_then(idle_screen),
        l.key.as_ref().and_then(idle_screen),
    ) else {
        return false;
    };
    let (d, iv) = gap(s, l);
    a.0 == b.0 && (ea - eb).abs() <= IDLE_EPOCH_TOLERANCE_S && d <= FALLBACK_CYCLES * iv
}

/// `ctx_main:<N>k` as tokens.
fn ctx_main(k: &EventKey) -> Option<i64> {
    let n: i64 = k
        .fingerprint
        .strip_prefix("ctx_main:")?
        .strip_suffix('k')?
        .parse()
        .ok()?;
    n.checked_mul(1000)
}

/// The 8-hex transcript id of a token row's detail
/// (`... <project-dir>/<uuid>.jsonl`), lowercase.
/// Test: `token_bucket_pairs_the_architect_transcript_one_bucket_apart`.
pub fn transcript_sid(detail: &str) -> Option<String> {
    let name = detail.trim_end().rsplit('/').next()?;
    let sid = name.get(..8)?;
    sid.bytes()
        .all(|b| b.is_ascii_hexdigit())
        .then(|| sid.to_ascii_lowercase())
}

/// The transcript id of a live `tm-architect` token row (`alerts.jsonl`).
pub fn architect_sid(row: &serde_json::Value) -> Option<String> {
    let own = row["session"].as_str() == Some(ARCHITECT_SESSION) && row["kind"] == "token";
    if !own {
        return None;
    }
    transcript_sid(row["detail"].as_str()?)
}

/// R2 on keys: `named` is a `tm-architect` `ctx_main` row and `label` a
/// `ctx_main` row under the fallback label of one of `sids` (the Architect's
/// own transcripts), at a PM bucket; the two values are one bucket step
/// apart: `named` is no PM bucket and no PM bucket lies between them.
fn bucket_pair(named: &EventKey, label: &EventKey, sids: &BTreeSet<String>) -> bool {
    let own = label
        .session
        .rsplit_once(':')
        .is_some_and(|(_, sid)| sids.contains(&sid.to_ascii_lowercase()));
    let (Some(n), Some(l)) = (ctx_main(named), ctx_main(label)) else {
        return false;
    };
    let (lo, hi) = (n.min(l), n.max(l));
    let adjacent = n != l
        && !PM_BUCKETS.contains(&n)
        && PM_BUCKETS.contains(&l)
        && !PM_BUCKETS.iter().any(|b| lo < *b && *b < hi);
    named.session == ARCHITECT_SESSION && is_fallback_label(&label.session) && own && adjacent
}

/// R2: one Architect transcript's `ctx_main` crossing, Rust under
/// `tm-architect` with its own buckets, Python under the fallback label with
/// the PM buckets, one bucket step apart, within [`IDENTITY_CYCLES`] cycles.
pub fn token_bucket(s: &Event, l: &Event, sids: &BTreeSet<String>) -> bool {
    let (Some(a), Some(b)) = (&s.key, &l.key) else {
        return false;
    };
    let (d, iv) = gap(s, l);
    a.kind == "token"
        && b.kind == "token"
        && d <= IDENTITY_CYCLES * iv
        && (bucket_pair(a, b, sids) || bucket_pair(b, a, sids))
}

/// One side of the join as [`pass`] sees it.
pub struct Side<'a> {
    /// The events.
    pub events: &'a [Event],
    /// Per event: paired, or folded into an earlier idle event.
    pub done: &'a mut [bool],
    /// Per event: folded into an earlier idle event.
    pub absorbed: &'a dyn Fn(usize) -> bool,
    /// Per event: already the partner of a relaxed pair.
    pub taken: &'a mut [bool],
}

impl Side<'_> {
    /// A head: neither paired nor folded.
    fn head(&self, i: usize) -> bool {
        !self.done[i] && !(self.absorbed)(i)
    }

    /// A partner: no pass paired it (a folded event qualifies) and no
    /// relaxed pair took it. #11826 critic: one-to-one, never a cover.
    fn free(&self, i: usize) -> bool {
        !self.taken[i] && (!self.done[i] || (self.absorbed)(i))
    }
}

/// Runs `rule(shadow, live)` over the heads the earlier passes left, one-to-one;
/// returns the rows it matched (one per pair) and the one-sided rows each side
/// lost (`in_scope` says a live row counts).
pub fn pass(
    s: &mut Side<'_>,
    l: &mut Side<'_>,
    rule: &dyn Fn(&Event, &Event) -> bool,
    in_scope: &dyn Fn(i64) -> bool,
) -> u64 {
    let mut made = 0;
    let (se, le) = (s.events, l.events);
    for (n, head) in se.iter().enumerate() {
        if !s.head(n) {
            continue;
        }
        let partner = (0..le.len())
            .filter(|&i| l.free(i) && rule(head, &le[i]))
            .min_by_key(|&i| (gap(head, &le[i]).0, i));
        let Some(i) = partner else {
            continue;
        };
        (s.done[n], s.taken[n]) = (true, true);
        (l.done[i], l.taken[i]) = (true, true);
        made += 1;
    }
    // A live head whose partner is a folded shadow event.
    for (i, head) in le.iter().enumerate() {
        if !l.head(i) || !in_scope(head.ts) {
            continue;
        }
        let partner = (0..se.len())
            .filter(|&n| s.free(n) && rule(&se[n], head))
            .min_by_key(|&n| (gap(&se[n], head).0, n));
        if let Some(n) = partner {
            (s.done[n], s.taken[n]) = (true, true);
            (l.done[i], l.taken[i]) = (true, true);
            made += 1;
        }
    }
    made
}

/// The strict side of the report (#11826 read B).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelaxReport {
    /// Alert counts with every relaxed rule off.
    pub alerts: Counts,
    /// Wake counts with every relaxed rule off.
    pub wakes: Counts,
    /// Each rule's count: alerts, wakes.
    pub rules: (Relaxed, Relaxed),
    /// Rows a relaxed rule matched: one-sided only in the strict numbers.
    pub rows: Vec<Unmatched>,
}

/// `strict` unmatched rows that `relaxed` matched (a multiset difference).
fn relaxed_rows(strict: &[Unmatched], relaxed: &[Unmatched]) -> Vec<Unmatched> {
    let mut left: Vec<&Unmatched> = relaxed.iter().collect();
    let mut out = Vec::new();
    for r in strict {
        match left.iter().position(|u| *u == r) {
            Some(i) => {
                left.swap_remove(i);
            }
            None => out.push(r.clone()),
        }
    }
    out
}

/// One section's events and its strict and relaxed joins.
pub type Section<'a> = (&'a [Event], &'a [Event], &'a Joined, &'a Joined);

/// The strict counts and the relaxed-only rows of both sections.
pub fn report(
    alerts: Section<'_>,
    wakes: Section<'_>,
    in_scope: &dyn Fn(i64) -> bool,
) -> RelaxReport {
    let mut rep = RelaxReport::default();
    for (k, (s, l, strict, relaxed)) in [alerts, wakes].into_iter().enumerate() {
        let a = parity_kind::tally(s, l, strict, in_scope);
        let b = parity_kind::tally(s, l, relaxed, in_scope);
        rep.rows.extend(relaxed_rows(&a.unmatched, &b.unmatched));
        if k == 0 {
            (rep.alerts, rep.rules.0) = (strict.counts, relaxed.relaxed);
        } else {
            (rep.wakes, rep.rules.1) = (strict.counts, relaxed.relaxed);
        }
    }
    rep
}

/// `matched` as a percent of every compared row; 100 when none.
fn pct(c: &Counts) -> f64 {
    let total = c.matched + c.scheduler_only + c.poller_only;
    if total == 0 {
        100.0
    } else {
        c.matched as f64 * 100.0 / total as f64
    }
}

/// Why: the Architect's conditions 1 and 2 on #11826: each relaxed rule's
/// own count, and strict next to relaxed for the same window.
/// What: one line per rule, then the strict counts and match rates next to
/// the relaxed (verdict) ones, both after the race exclusions.
/// Test: `relaxed_summary_prints_strict_and_relaxed_side_by_side`.
pub fn summary(alerts: &Counts, wakes: &Counts, r: &RelaxReport) -> String {
    let (ra, rw) = r.rules;
    let line = |what: &str, c: &Counts| {
        format!(
            "{what}: matched {} / scheduler-only {} / poller-only {}, match {:.1}%",
            c.matched,
            c.scheduler_only,
            c.poller_only,
            pct(c)
        )
    };
    format!(
        "relaxed idle-adjacent pairs (#11826; one session, since-epochs within {IDLE_EPOCH_TOLERANCE_S} s, within {FALLBACK_CYCLES} polls, screen hashes differ): alerts {}, wakes {}\n\
         relaxed token-bucket pairs (#11826; an Architect transcript's ctx_main under the PM-bucket fallback label against {ARCHITECT_SESSION}, one bucket step apart, within {IDENTITY_CYCLES} cycles): alerts {}, wakes {}\n\
         strict (relaxed rules off) {}; {}\n\
         relaxed (verdict) {}; {}\n",
        ra.idle_adjacent,
        rw.idle_adjacent,
        ra.token_bucket,
        rw.token_bucket,
        line("alerts", &r.alerts),
        line("wakes", &r.wakes),
        line("alerts", alerts),
        line("wakes", wakes),
    )
}
