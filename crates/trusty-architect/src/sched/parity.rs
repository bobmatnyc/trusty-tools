//! The parity report: shadow records against the live poller's output.
//!
//! Why: the Architect decides the cutover from numbers. The report answers
//! two questions over a time range: would the scheduler have raised the same
//! alerts, and would it have woken the Architect for the same events?
//! What: [`compute_full`] turns each ok [`ShadowRecord`] and the live rows
//! into events and pairs them with [`super::parity_join::join`]: by event
//! identity (session, kind, fingerprint) first, then by session and kind
//! within two cycles of the record (MB1595 fix round). Alerts: the record's
//! alerts against `inbox/alerts.jsonl`. Wakes: the record's non-Haiku
//! `woken_keys` (or, for a record written before them, one event when its
//! own triage woke by a rule: `woken` above `haiku_woken`) against the live
//! rule wakes of `inbox/triage.jsonl`, whose `id` is `alert_triage.alert_id`
//! of an `alerts.jsonl` row and so gives the fingerprint; with no triage
//! record, the `poll.log` cycle lines with `woken=N`, N > 0 (or `wake=sent`).
//! The wake phrase is not the decision: a dry run never sends, so its carried
//! `wake_pending` makes every later cycle print `would send`.
//! Haiku-path wakes count only in `haiku_excluded`; `il_cron` alerts and
//! wakes only in `il_cron_excluded` (unmeasurable in a dry run); `ctxwatch`
//! alerts and wakes only in `ctxwatch_excluded` (the two pollers share one
//! debounce file, so whichever runs first raises it); the [`UNRAISED`] kinds
//! only in `unraised_excluded` (#11826). The window-8 owner kinds join like
//! any other since the scheduler raises them (#11881). Unmatched `pm_message`
//! alerts and wakes an MCP ack raced leave the comparison, each on its own
//! evidence, and are kept in `ack_races` as the proof record
//! ([`super::parity_ack`], #11826 Dfp ruling); likewise the
//! `owner_answer` rows the live owner read proves raced, kept in
//! `owner_races`, while possible races, window-edge rows and live rows in a
//! failed shadow slot stay counted and are kept in `listed`
//! ([`super::parity_race`], #11826); `idle` and `dialog`
//! rows the live state proves raced are kept in `state_races`
//! ([`super::parity_live`]). `idle` pairs on the
//! screen hash, since-epochs within 300 s; `idle_relaxed` counts those;
//! `relaxed` counts each [`super::parity_relax`] rule, with the strict
//! numbers printed beside (#11826 read B). The report
//! keeps both numbers, identity-only and identity plus fallback, and the
//! pairs each method made; [`Report::passes`] uses identity plus fallback
//! against [`Thresholds`] (default 120 cycles and 95% for alerts and wakes),
//! and every per-step row (#12301 wire-3e).
//! [`load`] reads the files from a [`Layout`] since a time; [`render`]
//! prints it, [`render_by_kind`] adds the per-kind section. Rows with no
//! readable timestamp are counted in `unread`.
//! Test: `parity_joins_matched_scheduler_only_and_poller_only`,
//! `parity_counts_wakes_per_window`, `parity_ignores_failed_shadow_records`,
//! `parity_counts_only_cycles_whose_triage_woke`,
//! `parity_render_states_percentages_and_a_verdict`,
//! `parity_load_reads_the_three_files`, `parity_reports_identity_and_fallback_numbers`,
//! `parity_excludes_il_cron_with_its_reason`,
//! `parity_pairs_idle_alerts_whose_epochs_differ`,
//! `parity_excludes_ctxwatch_with_its_reason`,
//! `window6_excludes_kinds_a_dry_run_poll_never_raises`,
//! `window6_fixture_moves_toward_the_projection`,
//! `window8_owner_kinds_join_as_matched_or_one_sided_rows`,
//! `window8_ack_raced_pm_messages_are_excluded_with_a_proof_record`,
//! `race_rules_list_edge_and_failed_run_rows_without_excluding_them`.

use std::collections::{BTreeSet, HashMap};

use serde_json::Value;

use super::cutover::Thresholds;
use super::parity_ack::{self, AckRace};
use super::parity_intake;
use super::parity_join::{
    CTXWATCH, Event, FALLBACK_CYCLES, IDLE_EPOCH_TOLERANCE_S, IL_CRON, Joined, join_with,
};
use super::parity_kind::{self, ByKind, unraised_row};
use super::parity_live;
use super::parity_race::{self, Listed, read_lines};
use super::parity_relax::{self, Relax, RelaxReport};
use super::parity_remind;
use super::parity_step;
use super::shadow::{EventKey, ShadowAlert, ShadowRecord};
use super::slot::parse_iso;
use super::{Layout, SchedError};
use crate::poller::pm_intake::ANSWERED;
use crate::sha1::sha1_hex;

/// Matched / scheduler-only / poller-only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// In both.
    pub matched: u64,
    /// Only the scheduler's shadow.
    pub scheduler_only: u64,
    /// Only the live poller.
    pub poller_only: u64,
}

/// The report.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// Shadow records joined.
    pub cycles: u64,
    /// Shadow records that failed and were left out.
    pub failed_cycles: u64,
    /// Alert counts, identity plus fallback: the verdict's numbers.
    pub alerts: Counts,
    /// Wake counts, identity plus fallback: the verdict's numbers.
    pub wakes: Counts,
    /// Alert counts by identity alone.
    pub alerts_identity: Counts,
    /// Wake counts by identity alone.
    pub wakes_identity: Counts,
    /// Alert pairs made by identity and by the fallback.
    pub alert_pairs: (u64, u64),
    /// Wake pairs made by identity and by the fallback.
    pub wake_pairs: (u64, u64),
    /// Live rows without a readable timestamp.
    pub unread: u64,
    /// Wakes no triage rule decided (the Haiku path), on either side, left
    /// out of the wake counts and the verdict (MB1595).
    pub haiku_excluded: u64,
    /// `il_cron` alerts and wakes on either side, left out (MB1595 fix round).
    pub il_cron_excluded: u64,
    /// `ctxwatch` alerts and wakes on either side, left out (MB1595 window 4).
    pub ctxwatch_excluded: u64,
    /// Alert and wake `idle` pairs made on (session, kind, screen hash).
    pub idle_relaxed: (u64, u64),
    /// Strict counts, each relaxed rule's count, relaxed-only rows (#11826).
    pub relaxed: RelaxReport,
    /// [`UNRAISED`] alerts and wakes on either side, per kind, left out
    /// (#11826).
    pub unraised_excluded: [u64; 4],
    /// One proof line per [`UNRAISED`] row left out:
    /// `<kind> <side> <id>@<at> <session>` (#11826).
    pub unraised_rows: Vec<String>,
    /// Shadow lap-log lines (and files) that did not parse; their cycles
    /// prove no read ([`super::parity_intake`], #11826).
    pub shadow_laps_unreadable: u64,
    /// `idle` events folded into their episode's previous event (a transient
    /// screen within two polls), alerts plus wakes: (shadow, live) (#11826).
    pub idle_folded: (u64, u64),
    /// Alerts per kind, identity plus fallback (#11826).
    pub alerts_by_kind: ByKind,
    /// Wakes per kind, identity plus fallback (#11826).
    pub wakes_by_kind: ByKind,
    /// Unmatched `pm_message` alert and wake rows an ack raced, per
    /// [`parity_ack::classify`], left out of every count above: the proof
    /// record (#11826 Dfp ruling).
    pub ack_races: Vec<AckRace>,
    /// Unmatched `owner_answer` rows the live owner read proves raced, left
    /// out like `ack_races` (#11826, 2026-11-28 ruling).
    pub owner_races: Vec<AckRace>,
    /// Unmatched `idle` and `dialog` rows the live state proves raced, left
    /// out like `ack_races` (#11826, [`parity_live`]).
    pub state_races: Vec<AckRace>,
    /// Repeating-reminder alert and wake rows, either side, left out
    /// ([`parity_remind`], #13716).
    pub reminder_repeating_excluded: u64,
    /// One proof line per shadow-only row of a one-time reminder acked
    /// while pending, left out ([`parity_remind`], #13716).
    pub reminder_races: Vec<String>,
    /// Why the ledger state could not be read; no reminder row left out.
    pub reminder_ledger_error: Option<String>,
    /// Rows still counted but listed: possible races, window-edge rows and
    /// live rows in a failed shadow slot (#11826).
    pub listed: Vec<Listed>,
    /// `poll-phases.jsonl` lines (and unreadable files) and ok shadow start
    /// times that did not parse; while either is above 0 no `owner_answer`
    /// or `idle` row is proven (#11826 critic round).
    pub proof_unreadable: (u64, u64),
    /// The per-step section (`parity_step`, #12301 wire-3d).
    pub steps: parity_step::StepReport,
}

/// Kinds a dry-run poll never raises, left out of parity (#11826):
/// `meta_due` and `meta_miss` are appended by `scripts/meta_due.py:41,55,222`,
/// not a poll step; `factory_send_maxed` comes only from a live auto-send
/// (`fleet-poll.py:967-981`), which a dry run skips; `account_change` only
/// outside a dry run (`fleet-poll.py:2908`, `cycle_host::account_step`).
/// Test: `window6_excludes_kinds_a_dry_run_poll_never_raises`.
pub const UNRAISED: [&str; 4] = [
    "meta_due",
    "meta_miss",
    "factory_send_maxed",
    "account_change",
];

/// One live `alerts.jsonl` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveAlert {
    /// Unix seconds.
    pub ts: i64,
    /// Session and kind.
    pub key: ShadowAlert,
    /// The row's fingerprint, when it has one.
    pub fingerprint: Option<String>,
}

/// One live rule wake: its time and, when known, the alert it woke for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveWake {
    /// Unix seconds.
    pub ts: i64,
    /// Session, kind and fingerprint, when the alert row is known.
    pub key: Option<EventKey>,
    /// Session and kind, when the wake row names them.
    pub sk: Option<(String, String)>,
}

/// Joins `records` to the live rows; `live_wakes` are the times of live
/// rule-decided wakes.
pub fn compute(records: &[ShadowRecord], live: &[LiveAlert], live_wakes: &[i64]) -> Report {
    compute_with(records, live, live_wakes, &[])
}

/// [`compute`], with `live_haiku` the times of live Haiku-path wakes.
pub fn compute_with(
    records: &[ShadowRecord],
    live: &[LiveAlert],
    live_wakes: &[i64],
    live_haiku: &[i64],
) -> Report {
    let wakes: Vec<LiveWake> = live_wakes
        .iter()
        .map(|&ts| LiveWake {
            ts,
            key: None,
            sk: None,
        })
        .collect();
    compute_full(records, live, &wakes, live_haiku)
}

fn key_event(ts: i64, interval: i64, key: EventKey) -> Event {
    Event::keyed(ts, interval, key)
}

/// The report from records, live alerts, live rule wakes and live Haiku
/// wake times; see the module doc. No Architect transcript is known.
pub fn compute_full(
    records: &[ShadowRecord],
    live: &[LiveAlert],
    live_wakes: &[LiveWake],
    live_haiku: &[i64],
) -> Report {
    compute_sids(records, live, live_wakes, live_haiku, &BTreeSet::new())
}

/// [`compute_full`], `sids` the Architect's transcript ids (#11826 R2).
pub fn compute_sids(
    records: &[ShadowRecord],
    live: &[LiveAlert],
    live_wakes: &[LiveWake],
    live_haiku: &[i64],
    sids: &BTreeSet<String>,
) -> Report {
    let mut rep = Report::default();
    let ok: Vec<&ShadowRecord> = records.iter().filter(|r| r.ok).collect();
    rep.failed_cycles = (records.len() - ok.len()) as u64;
    rep.cycles = ok.len() as u64;
    let windows: Vec<(i64, i64)> = ok
        .iter()
        .map(|r| (r.slot, r.slot + r.interval_s as i64))
        .collect();
    let in_scope = |t: i64| windows.iter().any(|(a, b)| (*a..*b).contains(&t));
    let (mut sa, mut sw) = (Vec::new(), Vec::new());
    for r in &ok {
        let (t, iv) = (r.slot, r.interval_s as i64);
        match &r.alert_keys {
            Some(keys) => sa.extend(keys.iter().cloned().map(|k| key_event(t, iv, k))),
            None => sa.extend(r.alerts.iter().map(|a| Event {
                ts: t,
                interval: iv,
                key: None,
                sk: Some((a.session.clone(), a.kind.clone())),
            })),
        }
        match &r.woken_keys {
            Some(keys) => {
                rep.haiku_excluded += keys.iter().filter(|w| w.haiku).count() as u64;
                let rule = keys.iter().filter(|w| !w.haiku);
                sw.extend(rule.map(|w| key_event(t, iv, w.key.clone())));
            }
            None => {
                // See MB1595: the cycle's own triage decision, not the backlog.
                let haiku = r.haiku_woken.unwrap_or(0);
                rep.haiku_excluded += haiku;
                let woke = r.woken.map_or_else(
                    || {
                        r.wake_phrase
                            .as_deref()
                            .is_some_and(|w| w.starts_with("dry-run: would send"))
                    },
                    |w| w > haiku,
                );
                if woke {
                    sw.push(Event {
                        ts: t,
                        interval: iv,
                        key: None,
                        sk: None,
                    });
                }
            }
        }
    }
    rep.haiku_excluded += live_haiku.iter().filter(|t| in_scope(**t)).count() as u64;
    let la: Vec<Event> = live
        .iter()
        .map(|a| {
            let sk = Some((a.key.session.clone(), a.key.kind.clone()));
            let key = a.fingerprint.as_ref().map(|f| EventKey {
                session: a.key.session.clone(),
                kind: a.key.kind.clone(),
                fingerprint: f.clone(),
            });
            Event {
                ts: a.ts,
                interval: 0,
                key,
                sk,
            }
        })
        .collect();
    let lw: Vec<Event> = live_wakes
        .iter()
        .map(|w| Event {
            ts: w.ts,
            interval: 0,
            key: w.key.clone(),
            sk: w.sk.clone(),
        })
        .collect();
    // MB1595 fix round: il_cron is unmeasurable in a dry run (il-cron.py:249).
    // MB1595 window 4: ctxwatch shares live debounce state (C4), likewise out.
    // #11826: and the kinds a dry-run poll never raises (UNRAISED).
    // #11881: the window-8 owner kinds are raised now, so they join.
    let mut excluded = [0u64; 6];
    let mut unraised_rows = Vec::new();
    let mut drop_il = |v: Vec<Event>, live_side: bool| -> Vec<Event> {
        let mut rest = Vec::with_capacity(v.len());
        for e in v {
            let kind = e.sk.as_ref().map(|(_, k)| k.as_str());
            let unraised = kind.and_then(|k| UNRAISED.iter().position(|u| *u == k));
            let slot = match (kind, unraised) {
                (Some(IL_CRON), _) => 0,
                (Some(CTXWATCH), _) => 1,
                (_, Some(i)) => 2 + i,
                _ => {
                    rest.push(e);
                    continue;
                }
            };
            let counted = !live_side || in_scope(e.ts);
            excluded[slot] += u64::from(counted);
            // #11826: each never-raised row left out keeps a proof line.
            if let (true, Some(i)) = (counted, unraised) {
                unraised_rows.push(unraised_row(UNRAISED[i], &e, live_side));
            }
        }
        rest
    };
    let (sa, la) = (drop_il(sa, false), drop_il(la, true));
    let (sw, lw) = (drop_il(sw, false), drop_il(lw, true));
    [rep.il_cron_excluded, rep.ctxwatch_excluded] = [excluded[0], excluded[1]];
    rep.unraised_excluded = [excluded[2], excluded[3], excluded[4], excluded[5]];
    rep.unraised_rows = unraised_rows;
    // #11826 critic: identity-only and per-kind are strict; relaxed apart.
    let none = BTreeSet::new();
    let all = |s: &[Event], l: &[Event]| -> [Joined; 3] {
        let j = |f, r, ids| join_with(s, l, &in_scope, f, r, ids);
        [
            j(false, Relax::NONE, &none),
            j(true, Relax::NONE, &none),
            j(true, Relax::ALL, sids),
        ]
    };
    let ([ai, afs, af], [wi, wfs, wf]) = (all(&sa, &la), all(&sw, &lw));
    rep.idle_folded = (af.folded.0 + wf.folded.0, af.folded.1 + wf.folded.1);
    rep.alerts_by_kind = parity_kind::tally(&sa, &la, &afs, &in_scope);
    rep.wakes_by_kind = parity_kind::tally(&sw, &lw, &wfs, &in_scope);
    let (a, w) = ((&sa[..], &la[..], &afs, &af), (&sw[..], &lw[..], &wfs, &wf));
    rep.relaxed = parity_relax::report(a, w, &in_scope);
    (rep.alerts_identity, rep.alerts) = (ai.counts, af.counts);
    (rep.wakes_identity, rep.wakes) = (wi.counts, wf.counts);
    rep.alert_pairs = (af.by_identity, af.by_fallback);
    rep.wake_pairs = (wf.by_identity, wf.by_fallback);
    rep.idle_relaxed = (af.by_relaxed, wf.by_relaxed);
    // #12301 wire-3d: alerts, state and tap per ledger step.
    rep.steps = parity_step::tally(&ok, live);
    rep
}

/// `alert_triage.alert_id`: `sha1("session|kind|fingerprint|ts")[:10]`.
pub fn alert_id(session: &str, kind: &str, fingerprint: &str, ts: &str) -> String {
    let hex = sha1_hex(format!("{session}|{kind}|{fingerprint}|{ts}").as_bytes());
    hex.chars().take(10).collect()
}

/// Reads the shadow record, `alerts.jsonl`, `triage.jsonl` and `poll.log`
/// for rows at or after `since` (Unix seconds) and joins them.
///
/// # Errors
/// [`SchedError::Io`] when the shadow record exists but cannot be read;
/// [`SchedError::Parse`] when one of its lines is not a record. Missing
/// live files read as empty (the report then shows poller-only zero).
pub fn load(layout: &Layout, since: i64) -> Result<Report, SchedError> {
    let shadow_path = layout.shadow_log();
    let text = std::fs::read_to_string(&shadow_path)
        .map_err(|e| SchedError::io(format!("read {}", shadow_path.display()), e))?;
    let mut records = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let r: ShadowRecord = serde_json::from_str(line).map_err(|e| SchedError::Parse {
            what: shadow_path.display().to_string(),
            detail: e.to_string(),
        })?;
        if r.slot >= since {
            records.push(r);
        }
    }
    let mut unread = 0;
    let mut live = Vec::new();
    let mut ids: HashMap<String, EventKey> = HashMap::new();
    let mut sids = BTreeSet::new();
    for line in read_lines(&layout.alerts()) {
        let row: Option<Value> = serde_json::from_str(&line).ok();
        // #11826 R2: the Architect's own transcripts, from its token rows.
        sids.extend(row.as_ref().and_then(parity_relax::architect_sid));
        let parsed = row.as_ref().and_then(|v| {
            let raw_ts = v["ts"].as_str()?;
            let key = ShadowAlert {
                session: v["session"].as_str()?.to_owned(),
                kind: v["kind"].as_str()?.to_owned(),
            };
            let fp = v["fingerprint"].as_str().map(str::to_owned);
            Some((raw_ts.to_owned(), parse_iso(raw_ts)?, key, fp))
        });
        match parsed {
            Some((raw, ts, key, fp)) if ts >= since => {
                if let Some(f) = &fp {
                    let id = alert_id(&key.session, &key.kind, f, &raw);
                    let ek = EventKey {
                        session: key.session.clone(),
                        kind: key.kind.clone(),
                        fingerprint: f.clone(),
                    };
                    ids.insert(id, ek);
                }
                live.push(LiveAlert {
                    ts,
                    key,
                    fingerprint: fp,
                });
            }
            Some(_) => {}
            None => unread += 1,
        }
    }
    let (mut wakes, mut haiku) = (Vec::new(), Vec::new());
    let mut answered: HashMap<String, Vec<i64>> = HashMap::new();
    for line in read_lines(&layout.root.join("inbox/triage.jsonl")) {
        // #11826: a pm_intake held row, `reason` ANSWERED, `id` the message id.
        if line.contains(ANSWERED) {
            let row: Option<Value> = serde_json::from_str(&line).ok();
            let held = row
                .as_ref()
                .filter(|v| v["reason"].as_str() == Some(ANSWERED));
            if let Some((id, t)) =
                held.and_then(|v| Some((v["id"].as_str()?, parse_iso(v["ts"].as_str()?)?)))
            {
                answered.entry(id.to_owned()).or_default().push(t);
            }
        }
        // A wake row: `"decision": "wake"`; its `path` says rule or Haiku.
        if !line.contains("\"decision\": \"wake\"") {
            continue;
        }
        let row: Option<Value> = serde_json::from_str(&line).ok();
        let at = row
            .as_ref()
            .and_then(|v| Some((parse_iso(v["ts"].as_str()?)?, v)));
        match at {
            Some((t, v)) if t >= since => {
                if v["path"].as_str() == Some("haiku") {
                    haiku.push(t);
                    continue;
                }
                let key = v["id"].as_str().and_then(|i| ids.get(i)).cloned();
                let sk = match (v["session"].as_str(), v["kind"].as_str()) {
                    (Some(s), Some(k)) => Some((s.to_owned(), k.to_owned())),
                    _ => None,
                };
                wakes.push(LiveWake { ts: t, key, sk });
            }
            Some(_) => {}
            None => unread += 1,
        }
    }
    // No triage record: the poll.log cycle lines, with no Haiku split.
    let lines = if wakes.is_empty() && haiku.is_empty() {
        read_lines(&layout.poll_log())
    } else {
        Vec::new()
    };
    for line in lines {
        if !(line.contains(" panes=") && live_woke(&line)) {
            continue;
        }
        match line.split(' ').next().and_then(parse_iso) {
            Some(t) if t >= since => wakes.push(LiveWake {
                ts: t,
                key: None,
                sk: None,
            }),
            Some(_) => {}
            None => unread += 1,
        }
    }
    // #13716: repeating and acked-unfired reminder rows leave before the join.
    let rem = parity_remind::apply(layout, since, &mut records, &mut live, &mut wakes);
    let mut rep = compute_sids(&records, &live, &wakes, &haiku, &sids);
    rep.unread = unread;
    rem.fill(&mut rep);
    // #11826 fix round: the ack time is the earliest ack or reply row.
    let inbox = layout.root.join("inbox");
    let acked =
        parity_ack::earliest_acks(&[inbox.join("pm-acks.jsonl"), inbox.join("mcp-replies.jsonl")]);
    // #13234: the poller-only arm needs each message's arrival.
    let arrived = parity_ack::arrivals(&inbox);
    // #11826: cycle starts and ends, failed slots, and
    // the live owner reads (poll-phases.jsonl, rotated once to `.1`).
    let phases = [
        inbox.join("poll-phases.jsonl.1"),
        inbox.join("poll-phases.jsonl"),
    ];
    let mut t = parity_race::timeline(&records, &layout.runs(), &phases);
    t.live_idle = parity_live::idle_epochs(&live);
    // #11826: the shadow's own lap log bounds each cycle's PM-intake and
    // owner reads; the owner items carry `relayed_at`.
    let shadow = layout.shadow_dir();
    let laps = [
        shadow.join("poll-phases.jsonl.1"),
        shadow.join("poll-phases.jsonl"),
    ];
    parity_intake::fill(&mut t, &laps);
    t.items_dir = layout.root.join("local/owner-queue/items");
    rep.shadow_laps_unreadable = t.shadow_laps_unreadable;
    // #11826: Dfp ruling: ack-raced rows leave the comparison, with proof.
    parity_ack::apply(&mut rep, &answered, &acked, &arrived, &t);
    // #11826: listed, never silently dropped.
    let edges = parity_race::edges(&rep.alerts_by_kind, &rep.wakes_by_kind, &t);
    rep.listed.extend(edges);
    rep.listed
        .extend(parity_race::uncompared(&live, &wakes, &t));
    Ok(rep)
}

/// A live cycle line whose triage woke: `woken=N` with N > 0, or, on a line
/// from before the `woken=` field, `wake=sent`.
fn live_woke(line: &str) -> bool {
    match line.split(' ').find_map(|f| f.strip_prefix("woken=")) {
        Some(n) => n.parse::<u64>().is_ok_and(|n| n > 0),
        None => line.contains(" wake=sent"),
    }
}

/// The report as text against the default [`Thresholds`].
pub fn render(r: &Report) -> String {
    render_with(r, &Thresholds::default())
}

fn counts_line(what: &str, c: &Counts) -> String {
    format!(
        "{what}: matched {} / scheduler-only {} / poller-only {}\n",
        c.matched, c.scheduler_only, c.poller_only
    )
}

/// The report as text: the identity-plus-fallback counts the verdict uses,
/// the identity-only counts, the pairs per method, the exclusions, the match
/// percentages and the verdict against `th`, then every excluded row with
/// its proof and every listed row (#11826 follow-up A).
/// Test: `race_rules_print_every_row_without_by_kind`.
pub fn render_with(r: &Report, th: &Thresholds) -> String {
    let verdict = if r.passes(th) { "PASS" } else { "FAIL" };
    let mut s = format!(
        "cycles joined: {} (failed shadow runs left out: {})\n",
        r.cycles, r.failed_cycles
    );
    s += &counts_line("alerts", &r.alerts);
    s += &counts_line("wakes", &r.wakes);
    s += &counts_line("alerts (identity only)", &r.alerts_identity);
    s += &counts_line("wakes (identity only)", &r.wakes_identity);
    s += &format!(
        "pairs by identity / by +-2-cycle fallback: alerts {} / {}, wakes {} / {}\n",
        r.alert_pairs.0, r.alert_pairs.1, r.wake_pairs.0, r.wake_pairs.1
    );
    s += &format!(
        "idle pairs on (session, kind, screen hash), epochs within {} s: alerts {}, wakes {}\n",
        IDLE_EPOCH_TOLERANCE_S, r.idle_relaxed.0, r.idle_relaxed.1
    );
    s += &format!(
        "idle re-alerts folded into the previous one (a transient screen, within {} polls): shadow {}, live {}\n",
        FALLBACK_CYCLES, r.idle_folded.0, r.idle_folded.1
    );
    // #11826 read B: each relaxed rule's count; strict beside relaxed.
    s += &parity_relax::summary(&r.alerts, &r.wakes, &r.relaxed);
    s += &format!("live rows unread: {}\n", r.unread);
    s += &format!("haiku-path wakes excluded: {}\n", r.haiku_excluded);
    s += &format!(
        "il_cron excluded: {} (unmeasurable in dry run: il-cron.py:249)\n",
        r.il_cron_excluded
    );
    s += &format!(
        "ctxwatch excluded: {} (shared debounce state: the first poller to run raises it)\n",
        r.ctxwatch_excluded
    );
    s += &parity_remind::summary(r);
    let [due, miss, maxed, account] = r.unraised_excluded;
    s += &format!(
        "never raised by a dry-run poll, excluded: {} ({} {due}, {} {miss}, {} {maxed}, {} {account}: meta_due.py writes them; a dry run skips auto-send and the account check)\n",
        due + miss + maxed + account,
        UNRAISED[0],
        UNRAISED[1],
        UNRAISED[2],
        UNRAISED[3],
    );
    for row in &r.unraised_rows {
        s += &format!("  never raised: {row}\n");
    }
    // #11826: Dfp ruling: the excluded count, always printed.
    s += &parity_ack::summary(&r.ack_races);
    s += &format!(
        "shadow lap-log lines unreadable (#11826): {} (a cycle they cover proves no read)\n",
        r.shadow_laps_unreadable
    );
    // #11826: owner_answer exclusions, listed counts.
    s += &parity_race::summary(&r.owner_races, &r.listed, r.proof_unreadable);
    s += &parity_live::summary(&r.state_races);
    s += &format!(
        "alert match: {:.1}% (identity only {:.1}%)\nwake match: {:.1}% (identity only {:.1}%)\n",
        r.alert_pct(),
        pct(&r.alerts_identity),
        r.wake_pct(),
        pct(&r.wakes_identity),
    );
    s += &format!(
        "verdict: {verdict} (identity plus fallback; needs at least {} cycles and {:.1}% for alerts and for wakes)\n",
        th.min_cycles, th.min_match_pct,
    );
    // #12301 wire-3e: the per-step rows are part of the verdict.
    s += &parity_step::gate_line(&r.steps, th);
    // #11826 follow-up A: every excluded and listed row, never capped.
    s += &parity_ack::render_record(&r.ack_races);
    s += &parity_live::render(&r.state_races);
    s += &parity_race::render(&r.owner_races, &r.listed);
    // #12301 wire-3d: only once a record carries a ledger trace.
    if r.steps.traced > 0 {
        s += &parity_step::render(&r.steps, th);
    }
    s
}

/// [`render_with`], then, when `by_kind` is set, the per-kind section for
/// alerts and wakes with up to that many unmatched rows per kind.
///
/// Why: `parity --by-kind` / `--examples N` (#11826); without the flags the
/// output is exactly [`render_with`]'s.
/// What: `None` adds nothing; `Some(n)` appends [`parity_kind::render`] for
/// alerts then wakes, listing up to `n` unmatched rows per kind. The proof
/// records and listed rows are in [`render_with`], complete (#11826).
/// Test: `parity_by_kind_flag_prints_per_kind_rows_and_examples`,
/// `dfp_proof_record_lists_each_excluded_row_with_its_evidence`.
pub fn render_by_kind(r: &Report, th: &Thresholds, by_kind: Option<usize>) -> String {
    let mut s = render_with(r, th);
    if let Some(n) = by_kind {
        s += &parity_kind::render("alerts", &r.alerts_by_kind, n);
        s += &parity_kind::render("wakes", &r.wakes_by_kind, n);
    }
    s
}

/// `matched` as a percent of every compared item; 100 when none was compared.
fn pct(c: &Counts) -> f64 {
    let total = c.matched + c.scheduler_only + c.poller_only;
    if total == 0 {
        100.0
    } else {
        c.matched as f64 * 100.0 / total as f64
    }
}

impl Report {
    /// Alerts matched (identity plus fallback), percent of compared alerts.
    pub fn alert_pct(&self) -> f64 {
        pct(&self.alerts)
    }

    /// Wakes matched (identity plus fallback), percent of compared wakes.
    pub fn wake_pct(&self) -> f64 {
        pct(&self.wakes)
    }

    /// PASS: at least `th.min_cycles` joined cycles, both the alert and the
    /// wake match (identity plus fallback) at least `th.min_match_pct`, and
    /// every per-step row passes `parity_step::StepReport::passes`.
    /// Test: `parity_verdict_fails_on_a_differed_step_cycle`,
    /// `parity_verdict_fails_with_fewer_than_min_cycles`.
    pub fn passes(&self, th: &Thresholds) -> bool {
        self.cycles >= th.min_cycles
            && self.alert_pct() >= th.min_match_pct
            && self.wake_pct() >= th.min_match_pct
            // #12301 wire-3e: the per-step rows count by default.
            && self.steps.passes(th)
    }
}
