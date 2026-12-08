//! `task_progress.py` at freeze `2b2096bf06`, the points rule: a task's
//! `done_when` is split into points, and a point is met by an evidenced tick
//! or by one recorded event of the task's own id.
//!
//! Why: the Architect replaced the step rule (the former `progress` module) with a rule
//! that counts evidence per done-when point, so a figure no longer counts
//! output or borrows a parent task's number (#12294).
//! What: the pure functions [`split_points`], [`point_kind`], [`evidence_ref`],
//! [`pct_of`] and [`compute`]. The script's `MARKER_RE`, `OWNER_RE` and
//! `EVIDENCE_RE` are matched by hand over `crate::pystr`'s Python character
//! classes (the crate takes no `regex` dependency). The readers, the cursor
//! and `run` are not here.
//! Test: `tests/tasks_track_points.rs` (`points_golden_replays_against_the_port`,
//! `points_golden_records_its_source`, `pct_of_refuses_zero_points`).
// #12294: re-sync C1a-i, the points rule beside the old step rule; `run` moves to it in C1a-ii.

use std::collections::{BTreeMap, BTreeSet};

use super::track_events::TaskEvent;
use crate::pystr::{contains_ci, is_digit, is_space, is_word, parse_digits, starts_with_ci, strip};

/// `CAP`: the points rule shows at most this; the ledger close sets 100.
pub const CAP: i64 = 95;

/// A tick: `{point number (1-based): (done_at epoch, note)}` of done steps.
pub type Ticks = BTreeMap<usize, (f64, String)>;

/// The owner phrases of `OWNER_RE`, every optional part expanded.
const OWNER_PHRASES: [&str; 11] = [
    "ruled",
    "rules",
    "ruling",
    "owner answer",
    "owner answers",
    "owner approve",
    "owner approves",
    "owner rule",
    "owner rules",
    "approved by owner",
    "approved by the owner",
];

/// A failure of [`pct_of`], where the script raises.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum PointsError {
    /// `n` is 0: the script's `ZeroDivisionError`.
    #[error("pct_of: no points (ZeroDivisionError)")]
    NoPoints,
    /// A figure outside `i64` (Python's integers do not overflow).
    #[error("pct_of: figure out of range")]
    Overflow,
}

/// Which recorded event can meet a point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointKind {
    /// A merged `pr` row.
    Merged,
    /// A `commit` row.
    Committed,
    /// An `owner` row.
    Owner,
    /// No event: only a tick meets it.
    Tick,
}

impl PointKind {
    /// The script's name for the kind.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Merged => "merged",
            Self::Committed => "committed",
            Self::Owner => "owner",
            Self::Tick => "tick",
        }
    }
}

/// One task's figure: the script's `{pct, n, met, moving, met_points, last_activity}`.
#[derive(Debug, Clone, PartialEq)]
pub struct Progress {
    /// The shown percent, at most [`CAP`].
    pub pct: i64,
    /// How many points the `done_when` has.
    pub n: usize,
    /// How many points are met.
    pub met: usize,
    /// 1 when an unused event is newer than the last tick, else 0.
    pub moving: i64,
    /// The met point numbers, 1-based, ascending.
    pub met_points: Vec<usize>,
    /// The newest event or tick time, epoch seconds (0.0 with neither).
    pub last_activity: f64,
}

/// One `MARKER_RE` match: char offsets of the whole match and its number.
struct Marker {
    start: usize,
    end: usize,
    number: u64,
}

/// Why: a task's figure is met points over all points, so the points must be
/// read the same way every time.
/// What: Python `split_points` (lines 46-54): the stripped text split at its
/// numbered markers when there are at least two numbered 1, 2, ... in order,
/// else at semicolons; each part stripped, trailing dots cut, empty parts
/// dropped. Pass `""` for a missing `done_when`.
/// Test: `points_golden_replays_against_the_port`.
pub fn split_points(done_when: &str) -> Vec<String> {
    let text: Vec<char> = strip(done_when).chars().collect();
    let marks = markers(&text);
    let numbered = marks.len() >= 2 && marks.iter().zip(1u64..).all(|(m, want)| m.number == want);
    let parts: Vec<String> = if numbered {
        marks
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let end = marks.get(i + 1).map_or(text.len(), |next| next.start);
                text[m.end..end].iter().collect()
            })
            .collect()
    } else {
        text.iter()
            .collect::<String>()
            .split(';')
            .map(str::to_owned)
            .collect()
    };
    parts
        .iter()
        .map(|p| strip(strip(p).trim_end_matches('.')))
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Python `MARKER_RE.finditer`: `(?:^|\s)(\d{1,2})[.)]\s+`, non-overlapping.
fn markers(t: &[char]) -> Vec<Marker> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(m) = (pos..t.len()).find_map(|i| marker_at(t, i)) {
        pos = m.end;
        out.push(m);
    }
    out
}

/// A marker starting at `i`: the `^` branch (offset 0 only), then `\s`.
fn marker_at(t: &[char], i: usize) -> Option<Marker> {
    if i == 0
        && let Some((end, number)) = marker_body(t, 0)
    {
        return Some(Marker {
            start: 0,
            end,
            number,
        });
    }
    if t.get(i).is_some_and(|c| is_space(*c))
        && let Some((end, number)) = marker_body(t, i + 1)
    {
        return Some(Marker {
            start: i,
            end,
            number,
        });
    }
    None
}

/// `(\d{1,2})[.)]\s+` at `d`: the end offset and the number. Two digits are
/// tried before one, as the greedy `\d{1,2}` backtracks.
fn marker_body(t: &[char], d: usize) -> Option<(usize, u64)> {
    for len in [2, 1] {
        let Some(digits) = t.get(d..d + len) else {
            continue;
        };
        if !digits.iter().all(|c| is_digit(*c)) || !matches!(t.get(d + len), Some('.' | ')')) {
            continue;
        }
        let ws = d + len + 1;
        let end = ws + t[ws..].iter().take_while(|c| is_space(**c)).count();
        if end > ws {
            return Some((end, parse_digits(digits)?));
        }
    }
    None
}

/// Why: a point names the event that proves it ("merged", "committed", an
/// owner ruling); every other point needs a tick.
/// What: Python `point_kind` (lines 57-66): `merged` when the lowercased
/// point holds "merged", else `committed` for "committed", else `owner` when
/// `OWNER_RE` (caseless, word-bounded) finds an owner phrase, else `tick`.
/// Test: `points_golden_replays_against_the_port`.
pub fn point_kind(point: &str) -> PointKind {
    let low = point.to_lowercase();
    if low.contains("merged") {
        return PointKind::Merged;
    }
    if low.contains("committed") {
        return PointKind::Committed;
    }
    let t: Vec<char> = point.chars().collect();
    if owner_phrase(&t) {
        return PointKind::Owner;
    }
    PointKind::Tick
}

/// `re`'s `\b` at char offset `i`.
fn boundary(t: &[char], i: usize) -> bool {
    let before = i
        .checked_sub(1)
        .and_then(|j| t.get(j))
        .is_some_and(|c| is_word(*c));
    let after = t.get(i).is_some_and(|c| is_word(*c));
    before != after
}

/// `OWNER_RE.search`: some expanded phrase, caseless, with `\b` at both ends.
fn owner_phrase(t: &[char]) -> bool {
    if !OWNER_PHRASES.iter().any(|p| contains_ci(t, p)) {
        return false;
    }
    (0..t.len()).any(|i| {
        boundary(t, i)
            && OWNER_PHRASES.iter().any(|p| {
                let end = i + p.len();
                starts_with_ci(&t[i..], p) && boundary(t, end)
            })
    })
}

/// Why: a tick meets its point only when its note cites evidence; a bare
/// "done" counts for nothing.
/// What: Python `evidence_ref` (lines 69-72): the leftmost `EVIDENCE_RE`
/// match, alternatives tried in the script's order at each offset: a 7-40
/// lowercase-hex sha holding a digit, `#<digits>`, `run <id>` of five or more
/// digits, `item <id>`, a D/B/T id; `None` when there is none.
/// Test: `points_golden_replays_against_the_port`.
pub fn evidence_ref(note: &str) -> Option<String> {
    let t: Vec<char> = note.chars().collect();
    (0..t.len()).find_map(|i| {
        let end = sha_ref(&t, i)
            .or_else(|| pr_ref(&t, i))
            .or_else(|| run_ref(&t, i))
            .or_else(|| item_ref(&t, i))
            .or_else(|| dbt_ref(&t, i))?;
        Some(t[i..end].iter().collect())
    })
}

/// True when the char before `i` is not `\w` (`(?<![\w])`).
fn word_free_before(t: &[char], i: usize) -> bool {
    !i.checked_sub(1)
        .and_then(|j| t.get(j))
        .is_some_and(|c| is_word(*c))
}

/// True when the char at `i` is not `\w` (`(?![\w])`).
fn word_free_at(t: &[char], i: usize) -> bool {
    !t.get(i).is_some_and(|c| is_word(*c))
}

/// The length of the run starting at `i` whose chars satisfy `f`.
fn run_len(t: &[char], i: usize, f: impl Fn(char) -> bool) -> usize {
    t.get(i..)
        .map_or(0, |s| s.iter().take_while(|c| f(**c)).count())
}

/// `(?<![\w])(?=[0-9a-f]*\d)[0-9a-f]{7,40}(?![\w])`. A shorter take of the
/// hex run leaves a hex char next, which `(?![\w])` refuses, so only the
/// whole run can match; a `\d` just past it is `\w`, so the lookahead needs a
/// digit inside the run.
fn sha_ref(t: &[char], i: usize) -> Option<usize> {
    let hex = |c: char| c.is_ascii_digit() || ('a'..='f').contains(&c);
    let n = run_len(t, i, hex);
    let ok = word_free_before(t, i)
        && (7..=40).contains(&n)
        && t[i..i + n].iter().any(char::is_ascii_digit)
        && word_free_at(t, i + n);
    ok.then_some(i + n)
}

/// `#\d+`.
fn pr_ref(t: &[char], i: usize) -> Option<usize> {
    if t.get(i) != Some(&'#') {
        return None;
    }
    let n = run_len(t, i + 1, is_digit);
    (n >= 1).then_some(i + 1 + n)
}

/// `\brun[ :#]*\d{5,}`.
fn run_ref(t: &[char], i: usize) -> Option<usize> {
    if !boundary(t, i) || t.get(i..i + 3) != Some(&['r', 'u', 'n'][..]) {
        return None;
    }
    let digits = i + 3 + run_len(t, i + 3, |c| matches!(c, ' ' | ':' | '#'));
    let n = run_len(t, digits, is_digit);
    (n >= 5).then_some(digits + n)
}

/// `\bitem[ :#]+[A-Za-z]\w{1,5}\b`: the word run after the letter must be
/// 1-5 chars long, as a shorter take leaves `\w` next and fails `\b`.
fn item_ref(t: &[char], i: usize) -> Option<usize> {
    if !boundary(t, i) || t.get(i..i + 4) != Some(&['i', 't', 'e', 'm'][..]) {
        return None;
    }
    let sep = run_len(t, i + 4, |c| matches!(c, ' ' | ':' | '#'));
    let letter = i + 4 + sep;
    if sep == 0 || !t.get(letter).is_some_and(char::is_ascii_alphabetic) {
        return None;
    }
    let n = run_len(t, letter + 1, is_word);
    (1..=5).contains(&n).then_some(letter + 1 + n)
}

/// `(?<![\w])[DBT]\d[0-9a-z]{1,3}(?![\w])`.
fn dbt_ref(t: &[char], i: usize) -> Option<usize> {
    let lead = matches!(t.get(i), Some('D' | 'B' | 'T'))
        && t.get(i + 1).is_some_and(|c| is_digit(*c))
        && word_free_before(t, i);
    if !lead {
        return None;
    }
    let n = run_len(t, i + 2, |c| c.is_ascii_digit() || c.is_ascii_lowercase());
    ((1..=3).contains(&n) && word_free_at(t, i + 2 + n)).then_some(i + 2 + n)
}

/// Why: the shown figure is a rounded share of met points, with a moving
/// half point, kept under the close value.
/// What: Python `pct_of` (lines 86-88): `min(CAP, (100 * (2 * met + moving)
/// + n) // (2 * n))`, floor division as Python's `//`, so halves round up.
/// Errors: [`PointsError::NoPoints`] for `n == 0` (the script raises
/// `ZeroDivisionError`), [`PointsError::Overflow`] outside `i64`.
/// Test: `points_golden_replays_against_the_port`, `pct_of_refuses_zero_points`.
pub fn pct_of(met: i64, moving: i64, n: i64) -> Result<i64, PointsError> {
    if n == 0 {
        return Err(PointsError::NoPoints);
    }
    let num = met
        .checked_mul(2)
        .and_then(|m| m.checked_add(moving))
        .and_then(|m| m.checked_mul(100))
        .and_then(|m| m.checked_add(n))
        .ok_or(PointsError::Overflow)?;
    let den = n.checked_mul(2).ok_or(PointsError::Overflow)?;
    let q = num.checked_div(den).ok_or(PointsError::Overflow)?;
    let floor = if num % den != 0 && ((num < 0) != (den < 0)) {
        q - 1
    } else {
        q
    };
    Ok(floor.min(CAP))
}

/// The event pool a row feeds: a merged `pr`, a `commit` or an `owner` row.
fn pool_of(ev: &TaskEvent) -> Option<PointKind> {
    match ev.2.as_str() {
        "pr" if ev.4.to_uppercase() == "MERGED" => Some(PointKind::Merged),
        "commit" => Some(PointKind::Committed),
        "owner" => Some(PointKind::Owner),
        _ => None,
    }
}

/// Python's `x or 0.0` on a float.
fn or_zero(x: f64) -> f64 {
    if x == 0.0 { 0.0 } else { x }
}

/// Why: the dashboard figure of a live task, from its own evidence only.
/// What: Python `compute` (lines 91-117). `events` are the task's own
/// [`TaskEvent`] rows oldest first; `ticks` its done steps by point number.
/// A point is met by its tick when the note has an [`evidence_ref`], else by
/// the first unused row of its [`point_kind`] pool (one row per ref and pool).
/// `moving` is 1 when a row whose eid met nothing is newer than the newest
/// evidenced tick. `Ok(None)` when `done_when` has no points (pass `""` for a
/// missing one).
/// Errors: [`PointsError::Overflow`] from [`pct_of`] only.
/// Test: `points_golden_replays_against_the_port`.
pub fn compute(
    done_when: &str,
    events: &[TaskEvent],
    ticks: &Ticks,
) -> Result<Option<Progress>, PointsError> {
    let points = split_points(done_when);
    let n = points.len();
    if n == 0 {
        return Ok(None);
    }
    let mut pools: BTreeMap<&'static str, Vec<&TaskEvent>> = BTreeMap::new();
    for ev in events {
        if let Some(kind) = pool_of(ev) {
            let pool = pools.entry(kind.as_str()).or_default();
            if !pool.iter().any(|e| e.3 == ev.3) {
                pool.push(ev);
            }
        }
    }
    let mut met = Vec::new();
    let mut used = BTreeSet::new();
    let mut last_tick = 0.0_f64;
    for (i, text) in points.iter().enumerate() {
        let num = i + 1;
        if let Some((done_at, note)) = ticks.get(&num)
            && evidence_ref(note).is_some()
        {
            met.push(num);
            let at = or_zero(*done_at);
            if at > last_tick {
                last_tick = at;
            }
            continue;
        }
        let free = pools
            .get(point_kind(text).as_str())
            .and_then(|pool| pool.iter().find(|e| !used.contains(&e.0)));
        if let Some(e) = free {
            used.insert(e.0);
            met.push(num);
        }
    }
    let moving = i64::from(
        events
            .iter()
            .any(|e| !used.contains(&e.0) && e.1 > last_tick),
    );
    let mut last: Option<f64> = None;
    let candidates = events
        .iter()
        .map(|e| e.1)
        .chain(ticks.values().map(|t| or_zero(t.0)))
        .chain([0.0]);
    for x in candidates {
        // Python `max`: the first item no later item exceeds.
        if last.is_none_or(|cur| x > cur) {
            last = Some(x);
        }
    }
    let to_i64 = |v: usize| i64::try_from(v).map_err(|_| PointsError::Overflow);
    Ok(Some(Progress {
        pct: pct_of(to_i64(met.len())?, moving, to_i64(n)?)?,
        n,
        met: met.len(),
        moving,
        met_points: met,
        last_activity: last.unwrap_or(0.0),
    }))
}
