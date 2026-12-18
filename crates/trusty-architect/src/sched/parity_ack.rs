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
//! #11826: a poller-only row is excluded only when the
//! times prove it; an ack inside the shadow cycle is listed, still counted.
//! #11826: only a recorded intake read proves it,
//! the record's or its lap-log bounds ([`super::parity_intake`]).
//! #13397: when the shadow cycle logged its PM-intake read, that read decides
//! the row: proven, [`NOT_A_RACE`] (listed, counted), or in its second.
//! [`apply`] also takes out the `owner_answer` races of
//! [`super::parity_race`].
//! Test: `dfp_excludes_ack_raced_rows_with_evidence`,
//! `dfp_excludes_nothing_without_evidence`,
//! `dfp_exclusion_shrinks_the_denominator_only`,
//! `dfp_proof_record_lists_each_excluded_row_with_its_evidence`,
//! `poller_only_ack_race_reads_the_shadow_side`,
//! `poller_only_non_mcp_acked_row_stays_in_the_counts`,
//! `poller_only_row_that_arrived_before_its_shadow_window_stays_in`,
//! `race_rules_exclude_a_pm_message_the_ack_beat_to_the_shadow_read`,
//! `race_rules_count_and_list_an_ack_inside_the_shadow_cycle`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::parity::{Counts, Report};
use super::parity_kind::{ByKind, Unmatched};
use super::parity_live;
use super::parity_owner;
use super::parity_race::{self, Listed, LiveRead, NOT_A_RACE, POSSIBLE, ShadowCycle, head, iso_ms};
use super::slot::parse_iso;
use crate::classify::alerts::iso;
use crate::inbox::cursor::{Inbox, is_mcp_session};
use crate::poller::pm_intake::ANSWERED;
use crate::profiles::odict::as_str;

/// Most seconds between the shadow cycle start and the earliest ack or
/// reply for a scheduler-only row to count as ack-raced (#11826).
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
    /// Poller-only (#13397): the earliest ack or reply came whole seconds
    /// before the logged PM-intake read of the first shadow cycle to read
    /// the queue after the message `arrived`, so that read held it. The read
    /// is the record's `pm_intake`, else the bounds of the cycle's
    /// `events_pm_intake` lap ([`super::parity_intake`], #11826).
    IntakeRead {
        /// The earliest ack or reply.
        ack: i64,
        /// The message's `pm-messages.jsonl` `ts`.
        arrived: i64,
        /// The reading cycle's start.
        shadow_start: i64,
        /// The read's start and end, Unix ms.
        intake: (i64, i64),
    },
    /// Scheduler-only `owner_answer` ([`parity_race::owner_races`]): the
    /// answer came after the live cycle's latest possible owner read.
    OwnerRead {
        /// `answered_at`, Unix ms.
        answered_ms: i64,
        /// The live cycle's read bounds.
        live: LiveRead,
        /// The shadow cycle's start.
        shadow_start: i64,
    },
    /// Poller-only `owner_answer` ([`super::parity_owner`], #11826): the
    /// shadow read the owner queue before `answered_ms`, and its next read
    /// came after the item's `relayed_ms`, so it never saw it unrelayed.
    OwnerRelayed {
        /// `answered_at`, Unix ms.
        answered_ms: i64,
        /// The item's `relayed_at`, Unix ms.
        relayed_ms: i64,
        /// The last read before: its cycle start (s), latest bound (ms).
        before: (i64, i64),
        /// The next read: its cycle start (s), earliest bound (ms).
        after: (i64, i64),
    },
    /// Scheduler-only `idle` ([`super::parity_live`]): the shadow cycle
    /// started inside the `live` cycle, and the pane's next live
    /// `idle_since` is the start of the `next` live cycle.
    IdleAdopt {
        /// The shadow cycle's start.
        shadow_start: i64,
        /// The live cycle holding it.
        live: LiveRead,
        /// The next live `idle_since`.
        since: i64,
        /// The later live cycle that started at `since`.
        next: LiveRead,
    },
    /// Poller-only `dialog` ([`super::parity_live`]): captured between the
    /// ok shadow cycles starting `before` and `after`, with the `overrun`
    /// slot between them skipped.
    DialogOverrun {
        /// The ok shadow cycle start before the capture.
        before: i64,
        /// The overrun slot.
        overrun: i64,
        /// The ok shadow cycle start after the capture.
        after: i64,
    },
}

impl Evidence {
    /// The evidence strength a proof line names (#11826 Architect ruling,
    /// option b): `observed` when the live triage recorded the hold,
    /// `proven` when logged times prove it (#11826).
    pub fn label(&self) -> &'static str {
        match self {
            Evidence::LiveHeld { .. } => "observed",
            _ => "proven",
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
    /// One proof-record line: section, side, `id@at`, session (`-` when
    /// empty), evidence label ([`Evidence::label`]), evidence.
    pub fn line(&self) -> String {
        let u = &self.row;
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
            Evidence::IntakeRead {
                ack,
                arrived,
                shadow_start,
                intake,
            } => format!(
                "message arrived {}; earliest ack or reply {}, before the PM-intake read {} of the shadow cycle starting {}, the first to read the queue after the arrival, so that read held it as answered",
                iso(*arrived as f64),
                iso(*ack as f64),
                intake_span(*intake),
                iso(*shadow_start as f64)
            ),
            Evidence::OwnerRead {
                answered_ms,
                live,
                shadow_start,
            } => format!(
                "answered {}; the live cycle that started no earlier than {} read the owner queue no later than {} (poll-phases end {} + 1 s - {}.{:03} s of laps after owner_alerts); the shadow cycle starting {} raised it",
                iso_ms(*answered_ms),
                iso_ms(live.start_lo_ms),
                iso_ms(live.read_hi_ms),
                iso(live.end as f64),
                live.after_ms / 1000,
                live.after_ms % 1000,
                iso(*shadow_start as f64)
            ),
            Evidence::OwnerRelayed {
                answered_ms,
                relayed_ms,
                before,
                after,
            } => format!(
                "answered {}, relayed {}; the shadow cycle starting {} read the owner queue no later than {}, before the answer, and the next ok shadow cycle, starting {}, no earlier than {}, after the relay, so no shadow read saw it unrelayed",
                iso_ms(*answered_ms),
                iso_ms(*relayed_ms),
                iso(before.0 as f64),
                iso_ms(before.1),
                iso(after.0 as f64),
                iso_ms(after.1)
            ),
            Evidence::IdleAdopt {
                shadow_start,
                live,
                since,
                next,
            } => format!(
                "the shadow cycle started {}, inside the live cycle that started by {} and ended {}, before that cycle saved its idle state; the next live idle_since for {}, {}, is the start of the later live cycle that started {}-{}",
                iso(*shadow_start as f64),
                iso_ms(live.start_hi_ms),
                iso(live.end as f64),
                u.session,
                iso(*since as f64),
                iso_ms(next.start_lo_ms),
                iso_ms(next.start_hi_ms)
            ),
            Evidence::DialogOverrun {
                before,
                overrun,
                after,
            } => format!(
                "captured between the ok shadow cycles that started {} and {}, whose slot {} was skipped as an overrun; neither shadow capture holds a {} dialog",
                iso(*before as f64),
                iso(*after as f64),
                iso(*overrun as f64),
                u.session
            ),
        };
        format!(
            "{} {}: {}: {why}",
            self.section,
            head(u),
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

/// What one row's times say about the ack race.
enum Verdict {
    /// Proven or observed: the row leaves the comparison.
    Raced(Evidence),
    /// Counted and listed under a class, with its times.
    Listed(&'static str, String),
    /// Counted, not listed: the ack race has nothing to say about it.
    Counted,
}

/// `<start>-<end>` of a PM-intake read, in ms.
fn intake_span((s, e): (i64, i64)) -> String {
    format!("{}-{}", iso_ms(s), iso_ms(e))
}

/// The poller-only rule of [`classify`] for one row acked at `ack`.
fn poller_verdict(
    u: &Unmatched,
    id: &str,
    ack: i64,
    arrived: &HashMap<String, i64>,
    cycles: &[ShadowCycle],
) -> Verdict {
    // #11826: the message's arrival, not the live
    // row; the shadow intake holds only an MCP message as answered.
    let Some(t_msg) = arrived
        .get(id)
        .copied()
        .filter(|_| is_mcp_session(&u.session))
    else {
        return Verdict::Counted;
    };
    // #13397: a cycle reads the queue at its logged intake, else no earlier
    // than its start; the reader is the first to read after the arrival.
    let read_lo = |c: &ShadowCycle| c.intake.map_or(c.start * 1000, |(s, _)| s);
    let after = (t_msg + 1) * 1000;
    let reader = cycles
        .iter()
        .filter(|c| read_lo(c) >= after)
        .min_by_key(|c| read_lo(c));
    let Some(c) = reader else {
        return Verdict::Counted;
    };
    let (arr, acked) = (iso(t_msg as f64), iso(ack as f64));
    // #11826 critic LOW 4: an ack before the arrival proves nothing about
    // the shadow read; the row stays counted and is listed.
    if ack < t_msg {
        return Verdict::Listed(
            POSSIBLE,
            format!(
                "message arrived {arr}; earliest ack or reply {acked}, before the arrival, so it proves no shadow read"
            ),
        );
    }
    // #13397: an intake read in the arrival's second may have been first.
    let same = cycles
        .iter()
        .filter_map(|c| c.intake)
        .find(|(s, e)| *s < after && *e >= t_msg * 1000);
    if let Some(span) = same {
        return Verdict::Listed(
            POSSIBLE,
            format!(
                "message arrived {arr}, in the second of the PM-intake read {}; which shadow cycle read it first is not logged",
                intake_span(span)
            ),
        );
    }
    // #13397: the intake decides only when the cycle before it, without a
    // logged intake, cannot have read the message (fail-open otherwise).
    let prev = cycles
        .iter()
        .filter(|p| p.start < c.start)
        .max_by_key(|p| p.start);
    let prev_unknown = prev.is_some_and(|p| p.intake.is_none() && p.end.is_none_or(|e| e >= t_msg));
    if let Some(span @ (s, e)) = c.intake.filter(|_| !prev_unknown) {
        let start = iso(c.start as f64);
        return if (ack + 1) * 1000 <= s {
            Verdict::Raced(Evidence::IntakeRead {
                ack,
                arrived: t_msg,
                shadow_start: c.start,
                intake: span,
            })
        } else if ack * 1000 > e {
            Verdict::Listed(
                NOT_A_RACE,
                format!(
                    "message arrived {arr}; earliest ack or reply {acked}, after the PM-intake read {} of the shadow cycle starting {start}, the first to read the queue after the arrival; that read saw no ack",
                    intake_span(span)
                ),
            )
        } else {
            Verdict::Listed(
                POSSIBLE,
                format!(
                    "message arrived {arr}; earliest ack or reply {acked}, in the second of the PM-intake read {} of the shadow cycle starting {start}",
                    intake_span(span)
                ),
            )
        };
    }
    // #11826: the row leaves the count only on a recorded intake read; the
    // cycle start alone keeps it in.
    if ack < c.start {
        let gap = if c.intake.is_none() {
            "its PM-intake read is not logged"
        } else {
            "the cycle before it logged no PM-intake read and may have read the message"
        };
        return Verdict::Listed(
            POSSIBLE,
            format!(
                "message arrived {arr}; earliest ack or reply {acked}, before the start {} of the first ok shadow cycle after the arrival, but {gap}",
                iso(c.start as f64)
            ),
        );
    }
    // #11826: inside the cycle, the intake second is not logged.
    match c.end.filter(|e| ack <= *e) {
        Some(end) => Verdict::Listed(
            POSSIBLE,
            format!(
                "message arrived {arr}; earliest ack or reply {acked}, between the start {} and the end {} of the first ok shadow cycle after the arrival; the intake second is not logged",
                iso(c.start as f64),
                iso(end as f64)
            ),
        ),
        None => Verdict::Counted,
    }
}

/// The scheduler-only rule of [`classify`] for one row acked at `ack`.
fn scheduler_verdict(
    u: &Unmatched,
    id: &str,
    ack: i64,
    held: &HashMap<String, Vec<i64>>,
    cycles: &[ShadowCycle],
) -> Verdict {
    let live_held = held
        .get(id)
        .filter(|_| (0..=ACK_RACE_S).contains(&(ack - u.ts)));
    // #13397: the cycle that raised the row logged its intake read.
    let intake = cycles
        .iter()
        .find(|c| c.slot == u.ts)
        .and_then(|c| c.intake);
    if let Some(span @ (s, _)) = intake {
        let acked = iso(ack as f64);
        if (ack + 1) * 1000 <= s {
            return Verdict::Listed(
                NOT_A_RACE,
                format!(
                    "earliest ack or reply {acked}, before the PM-intake read {} of the shadow cycle that raised it; that read saw the ack",
                    intake_span(span)
                ),
            );
        }
        if live_held.is_none() {
            return Verdict::Listed(
                NOT_A_RACE,
                format!(
                    "earliest ack or reply {acked}, at or after the PM-intake read {}; no live cycle held it as answered",
                    intake_span(span)
                ),
            );
        }
    }
    match live_held {
        Some(times) => Verdict::Raced(Evidence::LiveHeld {
            held: times.clone(),
            ack,
        }),
        None => Verdict::Counted,
    }
}

/// The unmatched rows of one section the ack race explains, each with its
/// own evidence, and the rows it may explain or rules out (listed, counted).
///
/// Why: the Dfp ruling excludes a row only on that row's evidence, never by
/// kind (#11826): only times that prove the race
/// exclude a row, and a poller-only row is timed by its message's arrival,
/// not by the live row. #13397: the shadow's logged PM-intake read decides
/// the rows its start alone left open.
/// What: only [`ACK_RACE_KIND`] rows with an id and an ack or reply in
/// `acked`. A scheduler-only row counts when `held` (the live triage's
/// held-as-answered cycle start times by id; #11826: a triage `ts` is the
/// cycle start, not the hold time) has its id and its earliest ack or reply
/// lies 0 to [`ACK_RACE_S`] s after its cycle start; when its cycle logged
/// an intake read, an ack whole seconds before that read, or no live hold,
/// makes it [`NOT_A_RACE`]. A poller-only row needs
/// an `mcp:*` session ([`is_mcp_session`]) and an arrival in `arrived`
/// ([`arrivals`]); its reader is the first ok shadow cycle in `cycles`
/// whose logged intake read (else its start) is after the arrival. An ack
/// before the arrival, or an intake read in the arrival's second, is a
/// [`POSSIBLE`] listed row. With the reader's intake logged: an ack whole
/// seconds before the read is proven ([`Evidence::IntakeRead`]), after the
/// read [`NOT_A_RACE`], in its second [`POSSIBLE`]. Without it (or when the
/// cycle before, unlogged, may have read the message): an ack before its
/// start or up to its `runs.jsonl` end is [`POSSIBLE`] (#11826: no row
/// leaves the count without a recorded read). Anything else stays in,
/// unlisted. A cycle's read is its record's `pm_intake`, else its lap-log
/// bounds ([`super::parity_intake`]).
/// Test: `dfp_excludes_ack_raced_rows_with_evidence`,
/// `dfp_excludes_nothing_without_evidence`,
/// `poller_only_ack_race_reads_the_shadow_side`,
/// `poller_only_non_mcp_acked_row_stays_in_the_counts`,
/// `poller_only_row_that_arrived_before_its_shadow_window_stays_in`,
/// `race_rules_exclude_a_pm_message_the_ack_beat_to_the_shadow_read`,
/// `race_rules_count_and_list_an_ack_inside_the_shadow_cycle`,
/// `race_rules_keep_a_pm_message_acked_before_it_arrived`,
/// `shadow_laps_prove_a_pm_message_the_ack_beat_to_the_intake`,
/// `shadow_laps_missing_keep_the_pm_message_counted`,
/// `intake_record_proves_an_ack_before_the_shadow_read`,
/// `intake_record_rules_out_an_ack_after_the_shadow_read`,
/// `intake_record_rules_out_a_scheduler_only_row_acked_before_the_read`.
pub fn classify(
    section: &'static str,
    unmatched: &[Unmatched],
    held: &HashMap<String, Vec<i64>>,
    acked: &HashMap<String, i64>,
    arrived: &HashMap<String, i64>,
    cycles: &[ShadowCycle],
) -> (Vec<AckRace>, Vec<Listed>) {
    let (mut out, mut listed) = (Vec::new(), Vec::new());
    for u in unmatched.iter().filter(|u| u.kind == ACK_RACE_KIND) {
        let Some((id, ack)) = u
            .fingerprint
            .as_ref()
            .and_then(|f| Some((f, *acked.get(f)?)))
        else {
            continue;
        };
        let verdict = if u.poller {
            poller_verdict(u, id, ack, arrived, cycles)
        } else {
            scheduler_verdict(u, id, ack, held, cycles)
        };
        match verdict {
            Verdict::Raced(evidence) => out.push(AckRace {
                section,
                row: u.clone(),
                evidence,
            }),
            Verdict::Listed(class, why) => listed.push(Listed {
                class,
                section,
                row: u.clone(),
                why,
            }),
            Verdict::Counted => {}
        }
    }
    (out, listed)
}

/// Takes `races` out of `counts`, `identity`, `by_kind` and `strict`.
///
/// Every race is an unmatched row of the strict identity-plus-fallback join
/// (`by_kind`), so it is unmatched in the identity-only counts too; a row a
/// relaxed rule matched (`relaxed`, #11826) leaves only the strict counts.
/// The subtraction saturates all the same.
fn exclude(
    [counts, identity, strict]: [&mut Counts; 3],
    by_kind: &mut ByKind,
    relaxed: &mut Vec<Unmatched>,
    races: &[AckRace],
) {
    for r in races {
        let one = |c: &mut Counts| {
            let n = if r.row.poller {
                &mut c.poller_only
            } else {
                &mut c.scheduler_only
            };
            *n = n.saturating_sub(1);
        };
        match relaxed.iter().position(|u| *u == r.row) {
            Some(i) => {
                relaxed.swap_remove(i);
            }
            None => one(counts),
        }
        one(identity);
        one(strict);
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
/// What: [`classify`] and [`parity_race::owner_races`] over the alert then
/// the wake section's unmatched rows; each race leaves its section's counts
/// (scheduler-only or poller-only), identity-only counts and per-kind
/// section, and is kept in `rep.ack_races`, `rep.owner_races` or
/// `rep.state_races` ([`parity_live::live_races`]) as the proof record. The
/// possible races go to `rep.listed`.
/// Test: `dfp_exclusion_shrinks_the_denominator_only`,
/// `race_rules_exclude_an_owner_answer_answered_after_the_live_read`,
/// `live_races_exclude_a_proven_idle_adopt`.
pub fn apply(
    rep: &mut Report,
    held: &HashMap<String, Vec<i64>>,
    acked: &HashMap<String, i64>,
    arrived: &HashMap<String, i64>,
    t: &parity_race::Timeline,
) {
    // #11826: Dfp ruling, "Exclude them": per row, on its own evidence.
    let run = |section, by_kind: &ByKind| {
        let (acks, mut possible) =
            classify(section, &by_kind.unmatched, held, acked, arrived, &t.cycles);
        // #11826: the 2026-11-28 owner_answer ruling, proven by the live read.
        let (mut owner, unproven_owner) = parity_race::owner_races(section, &by_kind.unmatched, t);
        possible.extend(unproven_owner);
        // #11826: poller-only owner_answer, proven by the shadow read and relayed_at.
        let (relayed, unproven_relay) = parity_owner::poller_races(section, &by_kind.unmatched, t);
        owner.extend(relayed);
        possible.extend(unproven_relay);
        // #11826 follow-up B: idle adopt and dialog overrun.
        let (state, unproven) = parity_live::live_races(section, &by_kind.unmatched, t);
        possible.extend(unproven);
        (acks, owner, state, possible)
    };
    let (alerts, owner_a, state_a, possible_a) = run("alerts", &rep.alerts_by_kind);
    let (wakes, owner_w, state_w, possible_w) = run("wakes", &rep.wakes_by_kind);
    let all = |a: &[AckRace], o: &[AckRace], l: &[AckRace]| -> Vec<AckRace> {
        a.iter().chain(o).chain(l).cloned().collect()
    };
    // #11826 critic: a relaxed-only row is one-sided in the strict counts only.
    let mut relaxed = rep.relaxed.rows.clone();
    let r = &mut rep.relaxed;
    exclude(
        [&mut rep.alerts, &mut rep.alerts_identity, &mut r.alerts],
        &mut rep.alerts_by_kind,
        &mut relaxed,
        &all(&alerts, &owner_a, &state_a),
    );
    exclude(
        [&mut rep.wakes, &mut rep.wakes_identity, &mut r.wakes],
        &mut rep.wakes_by_kind,
        &mut relaxed,
        &all(&wakes, &owner_w, &state_w),
    );
    rep.ack_races = alerts.into_iter().chain(wakes).collect();
    rep.owner_races = owner_a.into_iter().chain(owner_w).collect();
    rep.state_races = state_a.into_iter().chain(state_w).collect();
    rep.listed = possible_a.into_iter().chain(possible_w).collect();
    rep.proof_unreadable = (t.dropped_phases, t.dropped_starts);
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
        "pm_message ack-raced rows excluded (#11826 Dfp): alerts {} (scheduler-only {a}, poller-only {ap}), wakes {} (scheduler-only {w}, poller-only {wp})\nack-race rule: scheduler-only (observed) held by the live triage as `{ANSWERED}` with the earliest ack or reply 0-{ACK_RACE_S} s after the shadow cycle start; poller-only (proven) with an `mcp:*` session and the earliest ack or reply, at or after the arrival, whole seconds before the recorded PM-intake read (the record's, else its shadow lap-log bounds) of the first ok shadow cycle to read the queue after the message arrived; after that read not a race, in its second a possible race; with no recorded read, an ack before that cycle's end is a possible race, listed and counted; a scheduler-only row acked before the read that raised it, or never held live, is not a race\n",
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
