//! The `pm_message` ack race: which unmatched rows it explains, their proof
//! record, and their exclusion from the comparison (#11826 Dfp ruling).
//!
//! Why: the live poller and the shadow both read the MCP message queue and
//! the ack files; whichever reads a message after the Architect acked it
//! holds it as [`ANSWERED`], so one side raises a `pm_message` the other
//! never does. The owner ruled (Dfp, "Exclude them") that such rows leave
//! the comparison, each with a record that proves its case.
//! What: [`classify`] picks the unmatched `pm_message` rows of one section
//! (alerts or wakes) whose own evidence shows the race, as [`AckRace`]s;
//! [`apply`] classifies both sections of a [`Report`] and takes the rows out
//! of its verdict counts, identity-only counts and per-kind section;
//! [`summary`] and [`render_record`] print the count and the proof record.
//! Only `pm_message` rows are classified: [`ANSWERED`] is a `pm_intake` hold
//! and the ack files key MCP message ids, which only `pm_message` carries.
//! Test: `dfp_excludes_ack_raced_rows_with_evidence`,
//! `dfp_excludes_nothing_without_evidence`,
//! `dfp_exclusion_shrinks_the_denominator_only`,
//! `dfp_proof_record_lists_each_excluded_row_with_its_evidence`,
//! `poller_only_ack_race_reads_the_shadow_side`,
//! `poller_only_non_mcp_acked_row_stays_in_the_counts`,
//! `poller_only_row_that_arrived_before_its_shadow_window_stays_in`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::parity::{Counts, Report};
use super::parity_kind::{ByKind, Unmatched};
use super::slot::parse_iso;
use crate::classify::alerts::iso;
use crate::inbox::cursor::{Inbox, is_mcp_session};
use crate::poller::pm_intake::ANSWERED;
use crate::profiles::odict::as_str;

/// Most seconds between the raising side's read and the earliest ack or
/// reply for the row to count as ack-raced (#11826).
pub const ACK_RACE_S: i64 = 120;

/// The only kind the ack race applies to.
pub const ACK_RACE_KIND: &str = "pm_message";

/// The evidence that one unmatched row was ack-raced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Evidence {
    /// Scheduler-only: the live cycles starting at `held` (every such
    /// cycle) held the message as [`ANSWERED`], and its earliest ack or
    /// reply came `ack - slot` seconds after the shadow cycle start.
    // #11826: a triage `ts` is the live cycle start, a lower bound on the
    // time the intake read the queue, not the moment of the hold.
    LiveHeld {
        /// The start times of the live cycles that held the id as answered.
        held: Vec<i64>,
        /// The earliest ack or reply.
        ack: i64,
    },
    /// Poller-only (#13234): the row's session is `mcp:*`, the message
    /// arrived after the start of the shadow window holding the live row, and
    /// the earliest ack or reply came after the live row and no later than
    /// `next_shadow`, the first shadow cycle start after the live row, so
    /// that cycle's intake was the first to read the message and held it.
    ShadowRead {
        /// The earliest ack or reply.
        ack: i64,
        /// The first ok shadow cycle start after the live row.
        next_shadow: i64,
    },
}

impl Evidence {
    /// The evidence strength a proof line names (#11826 Architect ruling,
    /// option b): `observed` when the live triage recorded the hold,
    /// `inferred` when only the ack and shadow cycle times imply it.
    pub fn label(&self) -> &'static str {
        match self {
            Evidence::LiveHeld { .. } => "observed",
            Evidence::ShadowRead { .. } => "inferred",
        }
    }
}

/// One excluded row and the evidence that classified it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AckRace {
    /// `alerts` or `wakes`.
    pub section: &'static str,
    /// The row: side, time (`slot` or live time), session and id.
    pub row: Unmatched,
    /// What the rule matched.
    pub evidence: Evidence,
}

impl AckRace {
    /// One proof-record line: section, side, `id@at`, session, evidence
    /// label ([`Evidence::label`]), evidence.
    pub fn line(&self) -> String {
        let u = &self.row;
        let side = if u.poller {
            "poller-only"
        } else {
            "scheduler-only"
        };
        let id = u.fingerprint.as_deref().unwrap_or("-");
        let at = iso(u.ts as f64);
        let why = match &self.evidence {
            Evidence::LiveHeld { held, ack } => {
                let held: Vec<String> = held.iter().map(|t| iso(*t as f64)).collect();
                format!(
                    "live cycle starting {} held it as answered; earliest ack or reply {}, {} s after the shadow cycle start",
                    held.join(", "),
                    iso(*ack as f64),
                    ack - u.ts
                )
            }
            Evidence::ShadowRead { ack, next_shadow } => format!(
                "earliest ack or reply {}, {} s after the live row; the next shadow cycle started {}, after the ack, so its intake would hold it as answered",
                iso(*ack as f64),
                ack - u.ts,
                iso(*next_shadow as f64)
            ),
        };
        format!(
            "{} {side} {id}@{at} {}: {}: {why}",
            self.section,
            u.session,
            self.evidence.label()
        )
    }
}

/// The earliest `ts` per `id` across the given JSONL files (#11826: the
/// inbox's `pm-acks.jsonl` and `mcp-replies.jsonl`). A missing file, or a row
/// without an `id` string or a readable `ts`, adds nothing.
pub fn earliest_acks(paths: &[PathBuf]) -> HashMap<String, i64> {
    let mut out: HashMap<String, i64> = HashMap::new();
    for path in paths {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        for line in text.lines() {
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let (Some(id), Some(t)) = (v["id"].as_str(), v["ts"].as_str().and_then(parse_iso))
            else {
                continue;
            };
            let e = out.entry(id.to_owned()).or_insert(t);
            *e = (*e).min(t);
        }
    }
    out
}

/// The arrival time per message id: each `inbox/pm-messages.jsonl` row's
/// `ts`, keyed by its id (`sha1(line)[:12]`, the `pm_message` fingerprint).
/// A missing file, or a row without a readable `ts`, adds nothing (#13234).
pub fn arrivals(inbox: &Path) -> HashMap<String, i64> {
    let inbox = Inbox {
        dir: inbox.to_path_buf(),
    };
    let mut out = HashMap::new();
    for m in inbox.messages() {
        let t = as_str(m.field("ts")).and_then(parse_iso);
        if let Some(t) = t {
            out.insert(m.id, t);
        }
    }
    out
}

/// The unmatched rows of one section the ack race explains, each with its
/// own evidence.
///
/// Why: the Dfp ruling excludes a row only on that row's evidence, never by
/// kind (#11826); #13234: a poller-only row was tested against the live
/// triage's held rows, which never hold a row the live side raised.
/// What: only [`ACK_RACE_KIND`] rows with an id. A scheduler-only row
/// counts when `held` (the live triage's held-as-answered cycle start times
/// by id; #11826: a triage `ts` is the cycle start, not the hold time) has
/// its id and its earliest ack or reply in `acked` lies 0 to [`ACK_RACE_S`]
/// s after its cycle start. A poller-only row counts when its earliest ack
/// or reply lies 0 to [`ACK_RACE_S`] s after the live row and no later than
/// the first ok shadow cycle start after the live row (`windows` starts),
/// its session is `mcp:*` ([`is_mcp_session`]), and its message's arrival
/// in `arrived` ([`arrivals`]) is after the start of the shadow window
/// holding the live row (the last ok cycle start at or before it): the
/// shadow reads each queue line once, so no earlier cycle read it, the next
/// cycle read it only after the ack, and its intake holds only an acked MCP
/// message as answered. A row with no `mcp:*` session, no arrival, or no
/// shadow window starting at or before it stays in the counts.
/// Test: `dfp_excludes_ack_raced_rows_with_evidence`,
/// `dfp_excludes_nothing_without_evidence`,
/// `poller_only_ack_race_reads_the_shadow_side`,
/// `poller_only_non_mcp_acked_row_stays_in_the_counts`,
/// `poller_only_row_that_arrived_before_its_shadow_window_stays_in`.
pub fn classify(
    section: &'static str,
    unmatched: &[Unmatched],
    held: &HashMap<String, Vec<i64>>,
    acked: &HashMap<String, i64>,
    arrived: &HashMap<String, i64>,
    windows: &[(i64, i64)],
) -> Vec<AckRace> {
    let near = |t: i64, start: i64| (0..=ACK_RACE_S).contains(&(t - start));
    let mut out = Vec::new();
    for u in unmatched.iter().filter(|u| u.kind == ACK_RACE_KIND) {
        let Some((id, ack)) = u
            .fingerprint
            .as_ref()
            .and_then(|f| Some((f, *acked.get(f)?)))
        else {
            continue;
        };
        let evidence = if u.poller {
            // #13234: the shadow side's read, not a live held row; the
            // shadow intake holds only an MCP message as answered.
            let mcp = is_mcp_session(&u.session);
            // #13234: an arrival before the start of the window holding the
            // row means an earlier shadow cycle already read it, and it never
            // rereads a line; no window or no arrival keeps the row in.
            let start = windows.iter().map(|(a, _)| *a).filter(|a| *a <= u.ts).max();
            let fresh = start.zip(arrived.get(id)).is_some_and(|(s, t)| *t > s);
            let next = windows.iter().map(|(a, _)| *a).filter(|a| *a > u.ts).min();
            next.filter(|n| mcp && fresh && near(ack, u.ts) && ack <= *n)
                .map(|next_shadow| Evidence::ShadowRead { ack, next_shadow })
        } else {
            held.get(id)
                .filter(|_| near(ack, u.ts))
                .map(|times| Evidence::LiveHeld {
                    held: times.clone(),
                    ack,
                })
        };
        if let Some(evidence) = evidence {
            out.push(AckRace {
                section,
                row: u.clone(),
                evidence,
            });
        }
    }
    out
}

/// Takes `races` out of `counts`, `identity` and `by_kind`.
///
/// Every race is an unmatched row of the identity-plus-fallback join, and
/// the identity pass is the same in both joins, so it is unmatched in the
/// identity-only counts too; the subtraction saturates all the same.
fn exclude(counts: &mut Counts, identity: &mut Counts, by_kind: &mut ByKind, races: &[AckRace]) {
    for r in races {
        let one = |c: &mut Counts| {
            let n = if r.row.poller {
                &mut c.poller_only
            } else {
                &mut c.scheduler_only
            };
            *n = n.saturating_sub(1);
        };
        one(counts);
        one(identity);
        if let Some(c) = by_kind.kinds.get_mut(&r.row.kind) {
            one(c);
        }
        if let Some(i) = by_kind.unmatched.iter().position(|u| *u == r.row) {
            by_kind.unmatched.remove(i);
        }
    }
}

/// Classifies both sections of `rep` and excludes the races it finds.
///
/// Why: the Dfp ruling changes the comparison only (#11826): the excluded
/// rows leave the verdict's denominators; matched, the other kinds, the
/// thresholds and the pass bar do not move.
/// What: [`classify`] over the alert then the wake section's unmatched rows,
/// then each race leaves its section's counts (scheduler-only or
/// poller-only), identity-only counts and per-kind section, and is kept in
/// `rep.ack_races` as the proof record.
/// Test: `dfp_exclusion_shrinks_the_denominator_only`.
pub fn apply(
    rep: &mut Report,
    held: &HashMap<String, Vec<i64>>,
    acked: &HashMap<String, i64>,
    arrived: &HashMap<String, i64>,
    windows: &[(i64, i64)],
) {
    // #11826: Dfp ruling, "Exclude them": per row, on its own evidence.
    let alerts = classify(
        "alerts",
        &rep.alerts_by_kind.unmatched,
        held,
        acked,
        arrived,
        windows,
    );
    let wakes = classify(
        "wakes",
        &rep.wakes_by_kind.unmatched,
        held,
        acked,
        arrived,
        windows,
    );
    exclude(
        &mut rep.alerts,
        &mut rep.alerts_identity,
        &mut rep.alerts_by_kind,
        &alerts,
    );
    exclude(
        &mut rep.wakes,
        &mut rep.wakes_identity,
        &mut rep.wakes_by_kind,
        &wakes,
    );
    rep.ack_races = alerts.into_iter().chain(wakes).collect();
}

/// The always-printed count line, then the rule line.
pub fn summary(races: &[AckRace]) -> String {
    let count = |section: &str, poller: bool| {
        races
            .iter()
            .filter(|r| r.section == section && r.row.poller == poller)
            .count()
    };
    let (a, ap) = (count("alerts", false), count("alerts", true));
    let (w, wp) = (count("wakes", false), count("wakes", true));
    format!(
        "pm_message ack-raced rows excluded (#11826 Dfp): alerts {} (scheduler-only {a}, poller-only {ap}), wakes {} (scheduler-only {w}, poller-only {wp})\nack-race rule: scheduler-only (observed) held by the live triage as `{ANSWERED}` with the earliest ack or reply 0-{ACK_RACE_S} s after the shadow cycle start; poller-only (inferred) with an `mcp:*` session, the message's arrival after the start of the shadow window holding the live row, and the earliest ack or reply 0-{ACK_RACE_S} s after the live row and no later than the next shadow cycle start\n",
        a + ap,
        w + wp,
    )
}

/// The proof record: a header with the count, then one [`AckRace::line`]
/// per excluded row, alerts first.
pub fn render_record(races: &[AckRace]) -> String {
    let mut s = format!(
        "ack-raced proof record (#11826 Dfp): {} rows excluded\n",
        races.len()
    );
    for r in races {
        s += &format!("  {}\n", r.line());
    }
    s
}
