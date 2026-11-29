//! `/usage` capture parsing: `usage.py`'s `parse_reset` and
//! `parse_usage_capture` (lines 74-153 at the P3 freeze 2088d57a4b).
//!
//! Why: `usage-probe.sh` captures Claude Code's `/usage` screen and hands it
//! to `usage.py ingest`, which turns it into a ledger reading; the screen
//! gives reset times as local wall clocks in a named zone (#12030 P3c2).
//! What: [`parse_reset`] resolves one `Resets ...` phrase to UTC through
//! [`Zone`], and [`parse_usage_capture`] reads the session, week and
//! per-model week blocks into a [`CacheData`]. The prototype's regular
//! expressions are matched by hand (the crate takes no `regex`, #9171 A1)
//! with Python's `\s` and `\d` classes from `crate::pystr`.
//! Fail-Open Check: a phrase Python reads as `None` is `Ok(None)`; every
//! case where Python raises (an unknown month or zone, a bad date, an
//! overflow) is an error, never a default reading or a UTC guess.
//! Test: `tests/parity_usage_capture.rs` (`parse_reset_matches_python_goldens`,
//! `parse_usage_capture_matches_python_goldens`), `tests/usage_ported.rs`.

use serde_json::{Map, Number, Value};

use super::ledger::CacheData;
use super::utc::UtcTime;
use super::zone::{Wall, Zone};
use crate::error::UsageError;
use crate::poller::pyfmt::py_float;
use crate::pystr::{is_digit, is_space, parse_digits, splitlines, strip};

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const DAY_US: i64 = 86_400 * 1_000_000;

/// `_TIME`'s groups: hour digits, minute digits, `a` or `p`.
struct Clock<'a> {
    hour: &'a [char],
    minute: Option<&'a [char]>,
    pm: bool,
}

/// Why: a `/usage` reset is a local wall time; the ledger stores UTC.
/// What: `parse_reset(text, captured)`. `"4:50pm (America/New_York)"` is the
/// next such time after `captured` (an equal time rolls a day);
/// `"Oct 9 at 3am (...)"` takes the first of this year and next that is at
/// or after `captured` minus a day, compared as wall clocks. No zone means
/// New York. The time-only form keeps the capture's `fold`, as `replace`
/// does; the date form resolves with `fold=0`.
/// Test: `parse_reset_matches_python_goldens`,
/// `test_time_only_reset_rolls_to_next_day`, `parse_reset_fails_closed`.
///
/// # Errors
/// [`UsageError::UnknownZone`], [`UsageError::UnknownMonth`],
/// [`UsageError::BadDate`] or [`UsageError::OutOfRange`], where Python raises.
pub fn parse_reset(text: &str, captured: UtcTime) -> Result<Option<UtcTime>, UsageError> {
    let chars: Vec<char> = strip(text).chars().collect();
    let Some((body, zone)) = match_resets(&chars) else {
        return Ok(None);
    };
    let body = trim(body);
    let tz = match zone {
        Some(key) => Zone::parse(&key.iter().collect::<String>())?,
        None => Zone::NEW_YORK,
    };
    let (cap, fold) = tz.wall_fold(captured)?;
    if let Some((month, day, clock)) = match_date(body) {
        let (hour, minute) = clock_fields(&clock)?;
        let name: String = month.iter().collect::<String>().to_lowercase();
        let month = MONTHS
            .iter()
            .position(|m| *m == name)
            .ok_or(UsageError::UnknownMonth(name))?;
        for year in [cap.year, cap.year + 1] {
            let cand = Wall {
                year,
                month: month as i64 + 1,
                day: digits(day)?,
                hour,
                minute,
                second: 0,
                micro: 0,
            };
            let at = cand.naive_micros()?;
            if at >= day_before(cap)? {
                return Ok(Some(tz.resolve(cand)?));
            }
        }
        return Ok(None);
    }
    let Some(clock) = match_clock(body, 0).filter(|(_, end)| *end == body.len()) else {
        return Ok(None);
    };
    let (hour, minute) = clock_fields(&clock.0)?;
    let cand = Wall {
        hour,
        minute,
        second: 0,
        micro: 0,
        ..cap
    };
    if cand.naive_micros()? <= cap.naive_micros()? {
        // `+ timedelta(days=1)` resets fold to 0.
        return Ok(Some(tz.resolve(cand.next_day()?)?));
    }
    Ok(Some(tz.resolve_fold(cand, fold)?))
}

/// Why: the ingest path turns a captured `/usage` screen into a ledger
/// reading (#12030 P3c2).
/// What: `parse_usage_capture(text, captured)`. A `Current session` line
/// opens the 5h block, `Current week` the week block (`(all models)`,
/// `(all)` or no parenthesis) or a per-model block; in a block, an
/// `N% used` line sets its percent (an integral float is an int) and a
/// `Resets` line its reset (`None` when unparseable; a model block's reset
/// is parsed and dropped). Later lines overwrite earlier ones. `None` when
/// neither a 5h nor a week percent is found.
/// Test: `parse_usage_capture_matches_python_goldens`,
/// `test_parse_usage_capture_sample`,
/// `test_parse_usage_capture_model_block_and_garbage`,
/// `parse_usage_capture_fails_closed`.
///
/// # Errors
/// [`UsageError::BadPercent`] for a percent `int()` cannot hold, or any
/// [`parse_reset`] error on a block's `Resets` line.
pub fn parse_usage_capture(text: &str, captured: UtcTime) -> Result<Option<CacheData>, UsageError> {
    let mut out = CacheData {
        pct5h: Value::Null,
        reset5h: None,
        pctwk: Value::Null,
        resetwk: None,
        weekly_models: Map::new(),
    };
    let mut block: Option<String> = None;
    for line in splitlines(text) {
        let s = strip(line);
        let low = s.to_lowercase();
        if low.starts_with("current session") {
            block = Some("5h".to_owned());
        } else if low.starts_with("current week") {
            let name = paren_group(s).map_or("all models".to_owned(), |g| strip(g).to_lowercase());
            let all = name == "all models" || name == "all";
            block = Some(if all {
                "wk".to_owned()
            } else {
                format!("model:{name}")
            });
        } else if let (Some(b), Some(pct)) = (&block, search_pct(s)) {
            let v = percent(&pct)?;
            match b.as_str() {
                "5h" => out.pct5h = v,
                "wk" => out.pctwk = v,
                model => {
                    out.weekly_models
                        .insert(model["model:".len()..].to_owned(), v);
                }
            }
        } else if let Some(b) = block.as_deref().filter(|_| s.starts_with("Resets")) {
            let dt = parse_reset(s, captured)?.map(UtcTime::iso);
            match b {
                "5h" => out.reset5h = dt,
                "wk" => out.resetwk = dt,
                _ => {}
            }
        }
    }
    if out.pct5h.is_null() && out.pctwk.is_null() {
        return Ok(None);
    }
    Ok(Some(out))
}

/// `_RESETS.search`: `Resets\s+(.*?)(?:\s*\(([A-Za-z_]+/[A-Za-z_]+)\))?\s*$`,
/// as `(body, zone)`.
fn match_resets(t: &[char]) -> Option<(&[char], Option<&[char]>)> {
    const WORD: [char; 6] = ['R', 'e', 's', 'e', 't', 's'];
    (0..t.len()).find_map(|i| {
        if !t[i..].starts_with(&WORD) {
            return None;
        }
        let q = skip_space(t, i + WORD.len());
        if q == i + WORD.len() {
            return None;
        }
        // The lazy body grows one character at a time; `.` stops at `\n`.
        for p in q..=t.len() {
            if p > q && t[p - 1] == '\n' {
                return None;
            }
            if let Some(end) = zone_group(t, p) {
                if skip_space(t, end.1) == t.len() {
                    return Some((&t[q..p], Some(&t[end.0..end.1 - 1])));
                }
            }
            if skip_space(t, p) == t.len() {
                return Some((&t[q..p], None));
            }
        }
        None
    })
}

/// `\s*\(([A-Za-z_]+/[A-Za-z_]+)\)` at `p`: the key's start and the index
/// after `)`.
fn zone_group(t: &[char], p: usize) -> Option<(usize, usize)> {
    let open = skip_space(t, p);
    if t.get(open) != Some(&'(') {
        return None;
    }
    let key = |c: char| c.is_ascii_alphabetic() || c == '_';
    let a = run(t, open + 1, key);
    if a == open + 1 || t.get(a) != Some(&'/') {
        return None;
    }
    let b = run(t, a + 1, key);
    (b > a + 1 && t.get(b) == Some(&')')).then_some((open + 1, b + 1))
}

/// `re.match` of `([A-Za-z]{3})[a-z]*\s+(\d{1,2})(?:\s+at)?\s+` + `_TIME`.
fn match_date(b: &[char]) -> Option<(&[char], &[char], Clock<'_>)> {
    if b.len() < 3 || !b[..3].iter().all(char::is_ascii_alphabetic) {
        return None;
    }
    let i = run(b, 3, |c| c.is_ascii_lowercase());
    let j = skip_space(b, i);
    let k = run(b, j, is_digit);
    if j == i || k == j || k - j > 2 {
        return None;
    }
    let after = skip_space(b, k);
    if after == k {
        return None;
    }
    let with_at = (b[after..].starts_with(&['a', 't']))
        .then(|| (after + 2, skip_space(b, after + 2)))
        .filter(|(a, s)| s > a)
        .and_then(|(_, s)| match_clock(b, s));
    let (clock, _) = with_at.or_else(|| match_clock(b, after))?;
    Some((&b[..3], &b[j..k], clock))
}

/// `_TIME` (`(\d{1,2})(?::(\d{2}))?\s*([ap]m)`) matched at `i`, with its end.
fn match_clock(b: &[char], i: usize) -> Option<(Clock<'_>, usize)> {
    let h = run(b, i, is_digit);
    if h == i || h - i > 2 {
        return None;
    }
    let tail = |at: usize| {
        let s = skip_space(b, at);
        let pm = match b.get(s) {
            Some('a') => false,
            Some('p') => true,
            _ => return None,
        };
        (b.get(s + 1) == Some(&'m')).then_some((pm, s + 2))
    };
    let two = b
        .get(h + 1..h + 3)
        .filter(|d| d.iter().all(|c| is_digit(*c)));
    if let (Some(':'), Some(mins)) = (b.get(h), two) {
        if let Some((pm, end)) = tail(h + 3) {
            let clock = Clock {
                hour: &b[i..h],
                minute: Some(mins),
                pm,
            };
            return Some((clock, end));
        }
    }
    let (pm, end) = tail(h)?;
    Some((
        Clock {
            hour: &b[i..h],
            minute: None,
            pm,
        },
        end,
    ))
}

/// `_clock`: `int(h) % 12` (+12 for pm) and `int(m or 0)`.
fn clock_fields(c: &Clock<'_>) -> Result<(i64, i64), UsageError> {
    let hour = digits(c.hour)? % 12 + if c.pm { 12 } else { 0 };
    Ok((hour, c.minute.map_or(Ok(0), digits)?))
}

/// `int()` of one or two `\d` characters.
fn digits(d: &[char]) -> Result<i64, UsageError> {
    parse_digits(d)
        .and_then(|n| i64::try_from(n).ok())
        .ok_or(UsageError::OutOfRange)
}

/// `cap - timedelta(days=1)` as naive microseconds; `OverflowError` below
/// year 1.
fn day_before(cap: Wall) -> Result<i64, UsageError> {
    if (cap.year, cap.month, cap.day) == (1, 1, 1) {
        return Err(UsageError::OutOfRange);
    }
    Ok(cap.naive_micros()? - DAY_US)
}

/// `_PCT.search`: `(\d+(?:\.\d+)?)\s*%\s*used`, the number's text.
fn search_pct(s: &str) -> Option<String> {
    let t: Vec<char> = s.chars().collect();
    (0..t.len()).find_map(|i| {
        let a = run(&t, i, is_digit);
        if a == i {
            return None;
        }
        let frac = (t.get(a) == Some(&'.'))
            .then(|| run(&t, a + 1, is_digit))
            .filter(|&f| f > a + 1);
        let tail = |n: usize| {
            let p = skip_space(&t, n);
            (t.get(p) == Some(&'%')
                && t[skip_space(&t, p + 1)..].starts_with(&['u', 's', 'e', 'd']))
            .then_some(n)
        };
        let end = frac.and_then(tail).or_else(|| tail(a))?;
        Some(t[i..end].iter().collect())
    })
}

/// `v = float(text); int(v) if v == int(v) else v`.
fn percent(text: &str) -> Result<Value, UsageError> {
    let bad = || UsageError::BadPercent(text.to_owned());
    let v = py_float(text).ok_or_else(bad)?;
    if !v.is_finite() {
        return Err(bad());
    }
    if v.fract() != 0.0 {
        return Number::from_f64(v).map(Value::Number).ok_or_else(bad);
    }
    // #12030 P3c2 ruling huge_integral_percent_refused: Python keeps an int
    // past i64; the ledger's Pct cannot, so the port refuses it.
    if v.abs() >= 9_223_372_036_854_775_808.0 {
        return Err(bad());
    }
    Ok(Value::from(v as i64))
}

/// `re.search(r"\(([^)]*)\)", s)`'s group.
fn paren_group(s: &str) -> Option<&str> {
    let open = s.find('(')?;
    let rest = &s[open + 1..];
    rest.find(')').map(|close| &rest[..close])
}

/// The index after the run of `pred` characters from `i`.
fn run(t: &[char], i: usize, pred: impl Fn(char) -> bool) -> usize {
    let mut j = i.min(t.len());
    while j < t.len() && pred(t[j]) {
        j += 1;
    }
    j
}

/// The index after the `\s` run from `i`.
fn skip_space(t: &[char], i: usize) -> usize {
    run(t, i, is_space)
}

/// Python `str.strip()` on a character slice.
fn trim(t: &[char]) -> &[char] {
    let start = run(t, 0, is_space);
    let mut end = t.len();
    while end > start && is_space(t[end - 1]) {
        end -= 1;
    }
    &t[start..end]
}
