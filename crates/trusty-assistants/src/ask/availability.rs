//! Deterministic free-slot computation over calendar listings (#13773).
//!
//! Why: free slots and buffers were model arithmetic over a lossy list, so
//! the assistants proposed slots that broke a buffer or missed an event.
//! What: [`free_slots`] turns `list_events` bodies into the free gaps of a
//! window; [`check_candidate`] tests one proposed slot against that result.
//! Reads only: nothing here needs a calendar write grant.
//! Test: `crate::ask::availability::tests` — the whole module.

use chrono::{DateTime, Duration, NaiveDate, Utc};
use chrono_tz::Tz;
use serde_json::Value;

use super::conflicts::{Classified, Source, classify, day_bounds};
use super::gw_backend::BackendError;

/// What to find: a slot of `duration` inside `[window_start, window_end)`,
/// clear of every busy event by `buffer_before` before the slot and
/// `buffer_after` after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AvailabilityRequest {
    pub window_start: DateTime<Utc>,
    pub window_end: DateTime<Utc>,
    pub duration: Duration,
    pub buffer_before: Duration,
    pub buffer_after: Duration,
}

/// One calendar's listing: a `list_events` body, or why it could not be read.
#[derive(Debug)]
pub struct CalendarRead<'a> {
    pub source: Source,
    pub listing: &'a Result<Value, BackendError>,
}

/// A calendar whose busy time is unknown, so its time is never counted free.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingSource {
    pub source: Source,
    pub reason: String,
}

/// A free gap `[start, end)` at least `duration` long; any start from
/// `start` to `latest_start` fits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FreeSlot {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub latest_start: DateTime<Utc>,
}

/// The result of [`free_slots`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Availability {
    /// Empty whenever `missing` is not: an unread calendar is not free time.
    pub slots: Vec<FreeSlot>,
    pub missing: Vec<MissingSource>,
    /// Busy intervals as read, before buffers, sorted and merged.
    pub busy: Vec<(DateTime<Utc>, DateTime<Utc>)>,
    /// Busy all-day events reaching the window; each blocks its whole days.
    pub all_day_events: usize,
}

impl Availability {
    /// Every source was read in full.
    pub fn complete(&self) -> bool {
        self.missing.is_empty()
    }
}

/// A request [`free_slots`] refuses before reading anything.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AvailabilityError {
    #[error("the window must end after it starts")]
    EmptyWindow,
    #[error("the duration must be positive")]
    NonPositiveDuration,
    #[error("a buffer must not be negative")]
    NegativeBuffer,
    #[error("no calendar was given")]
    NoSources,
}

/// The free slots of a window across calendar listings.
///
/// Why: #13773 — slot finding with buffers must be computed, not left to the
/// model, and an unread calendar must never read as free time.
/// What: classifies each row with [`classify`]: cancelled, declined and free
/// rows do not block. A busy all-day row blocks its whole days, from local
/// midnight of its first date to local midnight of its end date, in the
/// listing's `timeZone`. Each timed
/// row blocks `[start - buffer_after, end + buffer_before)`, so the slot keeps
/// `buffer_before` after the event before it and `buffer_after` before the
/// next one. Buffers separate a slot from events, not from the window edges:
/// a slot may start at `window_start` and end at `window_end`. Recurring
/// events count as their expanded instances (`singleEvents=true`, as
/// `gw_backend` lists them). A source is missing, and all slots withheld,
/// when its read failed, its body has no `items`, it carries a
/// `nextPageToken` (a partial list), it holds an unexpanded series row
/// (`recurrence`), a row is unreadable, or a busy all-day row has no day
/// bounds (no `timeZone`, or an end not after its start).
/// Test: `a_busy_all_day_row_blocks_its_whole_days`,
/// `a_free_all_day_row_does_not_block`,
/// `an_all_day_row_without_a_time_zone_marks_the_source_missing`,
/// `fixture_a_buffers_on_both_sides_leave_one_slot`,
/// `fixture_b_one_minute_more_leaves_no_slot`,
/// `buffer_before_is_kept_after_the_previous_event`,
/// `buffer_after_is_kept_before_the_next_event`,
/// `a_slot_may_start_at_the_window_start_and_end_at_its_end`,
/// `a_recurring_instance_blocks_its_own_occurrence`,
/// `an_unexpanded_series_marks_the_source_missing`,
/// `a_failed_source_is_missing_never_free`,
/// `bad_requests_are_refused`.
pub fn free_slots(
    request: &AvailabilityRequest,
    sources: &[CalendarRead<'_>],
) -> Result<Availability, AvailabilityError> {
    validate(request)?;
    if sources.is_empty() {
        return Err(AvailabilityError::NoSources);
    }
    let (mut busy, mut missing, mut all_day_events) = (Vec::new(), Vec::new(), 0);
    for read in sources {
        match busy_of(read, request) {
            Ok((intervals, all_day)) => {
                busy.extend(intervals);
                all_day_events += all_day;
            }
            Err(reason) => missing.push(MissingSource {
                source: read.source,
                reason,
            }),
        }
    }
    let busy = merge(busy);
    // #13773: a missing source withholds every slot rather than reading free.
    let slots = if missing.is_empty() {
        gaps(request, &busy)
    } else {
        Vec::new()
    };
    Ok(Availability {
        slots,
        missing,
        busy,
        all_day_events,
    })
}

/// Whether a proposed slot, as read from a draft, is confirmable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CandidateVerdict {
    /// Inside a free slot, with the requested duration.
    Fits,
    /// Not the requested duration, or not inside any free slot.
    Rejected,
    /// A source is missing, so no slot can be confirmed.
    Unknown,
}

/// Check one proposed `[start, end)` against an [`Availability`].
///
/// Why: #13773 — a drafted time must match the computed result even when the
/// availability call itself passed.
/// What: [`CandidateVerdict::Unknown`] when a source is missing; else
/// `Fits` only when `end - start` equals `request.duration` and the slot lies
/// inside one free slot.
/// Test: `a_draft_at_eleven_ten_is_rejected_and_eleven_thirty_fits`,
/// `a_candidate_with_a_missing_source_is_unknown`.
pub fn check_candidate(
    request: &AvailabilityRequest,
    availability: &Availability,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> CandidateVerdict {
    if !availability.complete() {
        return CandidateVerdict::Unknown;
    }
    let inside = availability
        .slots
        .iter()
        .any(|slot| slot.start <= start && end <= slot.end);
    if end - start == request.duration && inside {
        CandidateVerdict::Fits
    } else {
        CandidateVerdict::Rejected
    }
}

fn validate(request: &AvailabilityRequest) -> Result<(), AvailabilityError> {
    if request.window_end <= request.window_start {
        return Err(AvailabilityError::EmptyWindow);
    }
    if request.duration <= Duration::zero() {
        return Err(AvailabilityError::NonPositiveDuration);
    }
    if request.buffer_before < Duration::zero() || request.buffer_after < Duration::zero() {
        return Err(AvailabilityError::NegativeBuffer);
    }
    Ok(())
}

type Busy = Vec<(DateTime<Utc>, DateTime<Utc>)>;

/// One source's busy intervals that can touch the window (with buffers) and
/// its all-day count, or why the source cannot be trusted.
fn busy_of(
    read: &CalendarRead<'_>,
    request: &AvailabilityRequest,
) -> Result<(Busy, usize), String> {
    let body = read
        .listing
        .as_ref()
        .map_err(|e| format!("read failed: {e}"))?;
    if body.get("nextPageToken").is_some() {
        return Err("the list is partial (nextPageToken)".into());
    }
    let items = body
        .get("items")
        .and_then(Value::as_array)
        .ok_or("the list has no items")?;
    // A busy row matters when its padded span reaches into the window.
    let (reach_start, reach_end) = (
        request.window_start - request.buffer_before,
        request.window_end + request.buffer_after,
    );
    let (mut busy, mut all_day) = (Vec::new(), 0);
    for item in items {
        // #13773: a series master means the list was not expanded; its
        // instances, and so its busy time, are unknown.
        if item.get("recurrence").is_some() {
            return Err("an unexpanded recurring series (list without singleEvents)".into());
        }
        match classify(item, read.source) {
            Classified::Timed(e) if e.start < reach_end && reach_start < e.end => {
                busy.push((e.start, e.end));
            }
            Classified::Timed(_) | Classified::Excluded => {}
            // #13773: a busy all-day row (vacation, offsite) blocks its days;
            // free ones were already excluded by `classify`.
            Classified::AllDay { start, end } => {
                let (from, to) = all_day_span(body, start, end)?;
                if from < reach_end && reach_start < to {
                    busy.push((from, to));
                    all_day += 1;
                }
            }
            Classified::Unreadable => return Err("an event has no readable start and end".into()),
        }
    }
    Ok((busy, all_day))
}

/// The UTC span of all-day dates `[start, end)` in the listing's `timeZone`,
/// or why it has none.
fn all_day_span(
    body: &Value,
    start: NaiveDate,
    end: NaiveDate,
) -> Result<(DateTime<Utc>, DateTime<Utc>), String> {
    let no_bounds = || "an all-day event has no day bounds in this calendar".to_string();
    let zone = body
        .get("timeZone")
        .and_then(Value::as_str)
        .and_then(|z| z.parse::<Tz>().ok())
        .ok_or_else(no_bounds)?;
    if end <= start {
        return Err(no_bounds());
    }
    let (from, _) = day_bounds(start, zone).ok_or_else(no_bounds)?;
    let (to, _) = day_bounds(end, zone).ok_or_else(no_bounds)?;
    Ok((from, to))
}

/// Sort and merge overlapping or touching intervals.
fn merge(mut busy: Busy) -> Busy {
    busy.sort();
    let mut merged: Busy = Vec::with_capacity(busy.len());
    for (start, end) in busy {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}

/// The free gaps of the window around the padded busy intervals that are at
/// least `duration` long.
fn gaps(request: &AvailabilityRequest, busy: &Busy) -> Vec<FreeSlot> {
    // Padding can make neighbours overlap, so merge again after padding.
    let padded = merge(
        busy.iter()
            .map(|(s, e)| (*s - request.buffer_after, *e + request.buffer_before))
            .collect(),
    );
    let mut slots = Vec::new();
    let mut cursor = request.window_start;
    let ends = padded
        .iter()
        .copied()
        .chain(std::iter::once((request.window_end, request.window_end)));
    for (block_start, block_end) in ends {
        let gap_end = block_start.min(request.window_end);
        if gap_end - cursor >= request.duration {
            slots.push(FreeSlot {
                start: cursor,
                end: gap_end,
                latest_start: gap_end - request.duration,
            });
        }
        cursor = cursor.max(block_end);
        if cursor >= request.window_end {
            break;
        }
    }
    slots
}

#[cfg(test)]
#[path = "availability_tests.rs"]
mod tests;
