//! The poller-only `owner_answer` relay race (#11826, 2026-12-16 scope
//! ruling).
//!
//! Why: the live poller can read an answered owner item that the Architect
//! relays before the shadow's next owner read; the shadow then sees the
//! item relayed and raises nothing, so the row is poller-only. It leaves
//! the count only when both times are recorded to the second: the item's
//! `answered_at` (the row's fingerprint) and its `relayed_at`.
//! What: [`poller_races`] takes each poller-only [`OWNER_ANSWER`] row
//! (fingerprint `<id>@<answered_at>`) and reads `<items_dir>/<id>.json`.
//! The ok shadow cycles in start order each have an owner-read bound from
//! their lap log ([`super::parity_intake`]); a cycle without one is before
//! the answer only when its `runs.jsonl` end second is. The first cycle not
//! provably before the answer is the next read; the cycle before it is the
//! last read before. The row is proven ([`Evidence::OwnerRelayed`]) when
//! that last read's latest bound is before `answered_at` and the next
//! read's earliest bound is after both `answered_at` and `relayed_at`. A
//! next read wholly after the answer and before the relay saw the item
//! unrelayed: [`NOT_A_RACE`]. Anything else, including a missing or
//! unreadable item, an empty `relayed_at`, an item answered again since, or
//! a missing bound, is a [`POSSIBLE`] listed row and stays counted.
//! Test: `owner_relay_race_proves_a_poller_only_answer_relayed_before_the_next_shadow_read`,
//! `owner_relay_race_keeps_the_row_without_relayed_at`,
//! `owner_relay_race_keeps_the_row_when_the_item_is_unreadable`.

use std::path::Path;

use serde_json::Value;

use super::parity_ack::{AckRace, Evidence};
use super::parity_kind::Unmatched;
use super::parity_race::{Listed, NOT_A_RACE, OWNER_ANSWER, POSSIBLE, Timeline, iso_ms, parse_ms};
use crate::classify::alerts::iso;

/// One ok shadow cycle's owner read: start (s) and bounds (ms).
struct Read {
    start: i64,
    bounds: Option<(i64, i64)>,
    end: Option<i64>,
}

/// The row's item: `answered_at` and `relayed_at`, Unix ms.
fn item_times(items: &Path, id: &str, answered_ms: i64) -> Result<i64, String> {
    // #11826: an id is a path component; anything else proves nothing.
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(format!("item id {id:?} is not a plain id"));
    }
    let path = items.join(format!("{id}.json"));
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("owner item {} unreadable: {e}", path.display()))?;
    let v: Value = serde_json::from_str(&text)
        .map_err(|e| format!("owner item {} is not JSON: {e}", path.display()))?;
    let now_answered = v["answered_at"].as_str().and_then(parse_ms);
    if now_answered != Some(answered_ms) {
        return Err("the item's answered_at is no longer this answer's".to_owned());
    }
    let relayed = v["relayed_at"].as_str().unwrap_or("");
    let relayed_ms =
        parse_ms(relayed).ok_or_else(|| format!("relayed_at not recorded ({relayed:?})"))?;
    if relayed_ms < answered_ms {
        return Err(format!(
            "relayed_at {} is before answered_at",
            iso_ms(relayed_ms)
        ));
    }
    Ok(relayed_ms)
}

/// The shadow's owner reads, in start order.
fn reads(t: &Timeline) -> Vec<Read> {
    let mut out: Vec<Read> = t
        .cycles
        .iter()
        .map(|c| Read {
            start: c.start,
            bounds: t.shadow_laps.get(&c.slot).and_then(|l| l.owner),
            end: c.end,
        })
        .collect();
    out.sort_by_key(|r| r.start);
    out
}

/// `Ok(evidence)` proven, `Err((class, why))` listed; see the module doc.
fn proof(u: &Unmatched, t: &Timeline) -> Result<Evidence, (&'static str, String)> {
    let possible = |why: String| (POSSIBLE, why);
    let (id, answered) = u
        .fingerprint
        .as_deref()
        .and_then(|f| f.split_once('@'))
        .ok_or_else(|| possible("unreadable fingerprint".to_owned()))?;
    let answered_ms =
        parse_ms(answered).ok_or_else(|| possible("unreadable answered_at".to_owned()))?;
    let relayed_ms = item_times(&t.items_dir, id, answered_ms).map_err(possible)?;
    let reads = reads(t);
    let before = |r: &Read| match (r.bounds, r.end) {
        (Some((_, hi)), _) => hi < answered_ms,
        (None, Some(end)) => (end + 1) * 1000 <= answered_ms,
        (None, None) => false,
    };
    let Some(j) = reads.iter().position(|r| !before(r)) else {
        return Err(possible(
            "no ok shadow cycle read the owner queue after the answer".to_owned(),
        ));
    };
    let last = j
        .checked_sub(1)
        .and_then(|i| reads[i].bounds.map(|b| (reads[i].start, b)))
        .ok_or_else(|| possible("no logged shadow owner read before the answer".to_owned()))?;
    let next = &reads[j];
    let Some((lo, hi)) = next.bounds else {
        return Err(possible(format!(
            "the shadow cycle starting {} logged no owner read",
            iso(next.start as f64)
        )));
    };
    if lo > answered_ms && lo > relayed_ms {
        return Ok(Evidence::OwnerRelayed {
            answered_ms,
            relayed_ms,
            before: (last.0, last.1.1),
            after: (next.start, lo),
        });
    }
    let span = format!("{}-{}", iso_ms(lo), iso_ms(hi));
    if lo > answered_ms && hi < relayed_ms {
        return Err((
            NOT_A_RACE,
            format!(
                "the shadow read the owner queue at {span}, after the answer and before relayed_at {}; it saw the item unrelayed",
                iso_ms(relayed_ms)
            ),
        ));
    }
    Err(possible(format!(
        "the next shadow owner read {span} does not lie after both the answer and relayed_at {}",
        iso_ms(relayed_ms)
    )))
}

/// The poller-only `owner_answer` rows of one section the relay proves
/// raced, and the rest as listed rows; see the module doc.
pub fn poller_races(
    section: &'static str,
    unmatched: &[Unmatched],
    t: &Timeline,
) -> (Vec<AckRace>, Vec<Listed>) {
    let (mut out, mut listed) = (Vec::new(), Vec::new());
    for u in unmatched
        .iter()
        .filter(|u| u.poller && u.kind == OWNER_ANSWER)
    {
        match proof(u, t) {
            Ok(evidence) => out.push(AckRace {
                section,
                row: u.clone(),
                evidence,
            }),
            Err((class, why)) => listed.push(Listed {
                class,
                section,
                row: u.clone(),
                why: format!("owner answer relay not proven: {why}"),
            }),
        }
    }
    (out, listed)
}
