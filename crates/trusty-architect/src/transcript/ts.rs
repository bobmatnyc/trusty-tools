//! `datetime.fromisoformat(s.replace("Z", "+00:00")).timestamp()` for transcript stamps (#12277).
//!
//! Why: every transcript reader turns `timestamp` into epoch seconds this
//! way, and a stamp Python refuses must be refused here too.
//! What: [`parse_ts`] reads `YYYY-MM-DD`, then optionally `T` or a space and
//! `HH[:MM[:SS[.frac|,frac]]]`, then an optional `Z` or `±HH[:MM[:SS]]`
//! offset. Fraction digits past six are dropped, as Python drops them. A
//! naive stamp is UTC; `24:00` is the next midnight.
//! Test: `transcript_records_match_python_goldens` (the `timestamps` fixture).

use chrono::NaiveDate;

fn digits(s: &[u8], n: usize) -> Option<(i64, &[u8])> {
    if s.len() < n || !s[..n].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let v = s[..n]
        .iter()
        .fold(0_i64, |a, d| a * 10 + i64::from(d - b'0'));
    Some((v, &s[n..]))
}

/// `[:]NN` after the first field of a time or an offset.
fn field(s: &[u8], colon: bool) -> Option<(i64, &[u8])> {
    let s = if colon { s.strip_prefix(b":")? } else { s };
    digits(s, 2)
}

/// Seconds east of UTC for `Z`, `±HH`, `±HH:MM`, `±HHMM`, `±HH:MM:SS`.
fn offset(s: &[u8]) -> Option<i64> {
    match s.first()? {
        b'Z' if s.len() == 1 => Some(0),
        &sign @ (b'+' | b'-') => {
            let (h, mut rest) = digits(&s[1..], 2)?;
            let colon = rest.first() == Some(&b':');
            let mut secs = h * 3600;
            for unit in [60, 1] {
                if rest.is_empty() {
                    break;
                }
                let (v, r) = field(rest, colon)?;
                secs += v * unit;
                rest = r;
            }
            if !rest.is_empty() || h > 23 {
                return None;
            }
            Some(if sign == b'-' { -secs } else { secs })
        }
        _ => None,
    }
}

/// Epoch seconds of an ISO stamp, `None` when Python's `fromisoformat` would raise.
pub fn parse_ts(stamp: &str) -> Option<f64> {
    let s = stamp.as_bytes();
    let (y, s) = digits(s, 4)?;
    let s = s.strip_prefix(b"-")?;
    let (mo, s) = digits(s, 2)?;
    let s = s.strip_prefix(b"-")?;
    let (d, mut s) = digits(s, 2)?;
    let date = NaiveDate::from_ymd_opt(
        i32::try_from(y).ok()?,
        u32::try_from(mo).ok()?,
        u32::try_from(d).ok()?,
    )?;
    let (mut h, mut mi, mut sec, mut micros) = (0, 0, 0, 0);
    if let Some((&sep, rest)) = s.split_first()
        && (sep == b'T' || sep == b' ')
    {
        let (v, mut r) = digits(rest, 2)?;
        h = v;
        let colon = r.first() == Some(&b':');
        if let Some((v, rr)) = field(r, colon).filter(|_| r.first() != Some(&b'Z')) {
            mi = v;
            r = rr;
            if let Some((v, rr)) = field(r, colon) {
                sec = v;
                r = rr;
                if let Some(rest) = r.strip_prefix(b".").or_else(|| r.strip_prefix(b",")) {
                    let n = rest.iter().take_while(|c| c.is_ascii_digit()).count();
                    if n == 0 {
                        return None;
                    }
                    let (frac, rr) = digits(rest, n.min(6))?;
                    micros = frac * 10_i64.pow(u32::try_from(6 - n.min(6)).ok()?);
                    r = &rr[n - n.min(6)..];
                }
            }
        }
        s = r;
    }
    // Python takes `24:00:00` as the next midnight, and no other hour 24.
    if h > 24 || mi > 59 || sec > 59 || (h == 24 && mi + sec + micros > 0) {
        return None;
    }
    let east = if s.is_empty() { 0 } else { offset(s)? };
    let days = date
        .signed_duration_since(NaiveDate::from_ymd_opt(1970, 1, 1)?)
        .num_days();
    let whole = days * 86_400 + h * 3600 + mi * 60 + sec - east;
    // Python divides integer microseconds by 10**6, correctly rounded.
    Some((whole * 1_000_000 + micros) as f64 / 1e6)
}
