//! The brief and request id grammar of `brief_ids.py` at the 2b2096bf06 freeze (#12294).
//!
//! Why: decision Ddh (2026-12-06) widened brief ids past the 65,536 four-hex
//! numbers: new `MB` ids take four base-34 digits with at least one digit
//! outside `0-9a-f`, and requests get their own `MR` family. Every reader and
//! the allocator must agree on one number per id.
//! What: the alphabet [`DIGITS`], [`b34`] / [`enc34`], the id predicates
//! (`BRIEF_ID_RE`, `REQ_ID_RE`, `ANY_ID_RE`, and the two shared patterns
//! [`PREFIXED_PATTERN`] / [`ID_PATTERN`]), [`try_number`] and the two
//! allocation rules [`next_brief`] / [`next_request`]. Matching is by hand
//! (the crate takes no regex dependency); a `^...$` `re.match` also accepts
//! one final `\n`, as Python's `$` does.
//! Test: `brief_ids_grammar_matches_the_freeze_goldens`,
//! `malformed_ids_are_refused`, `allocation_skips_all_hex_candidates`,
//! `allocation_crosses_the_65535_65536_boundary`.

/// `DIGITS`: base 34, `0-9` and `a-z` without `l` and `o`.
pub const DIGITS: &str = "0123456789abcdefghijkmnpqrstuvwxyz";
/// `SPACE`: the old hex numbers are `0..SPACE`; a new `MB` id numbers from `SPACE`.
pub const SPACE: u32 = 1 << 16;
/// `34 ** 4`: the count of four-digit base-34 strings.
pub const B34_SPACE: u32 = 34 * 34 * 34 * 34;
/// `PREFIXED_PATTERN`: `MB` or `MR` and four base-34 digits (a superset of `MB` + four hex).
pub const PREFIXED_PATTERN: &str = "(?:MB|MR)[0-9a-km-np-z]{4}";
/// `ID_PATTERN`: the readers' id, `MB`/`MR` + four base-34, or old `MB` / legacy `B` + four hex.
pub const ID_PATTERN: &str = "(?:MB[0-9a-km-np-z]{4}|MR[0-9a-km-np-z]{4}|M?B[0-9a-f]{4})";

/// Why: an id outside the grammar, or past its space, must fail loudly, never read as 0.
/// What: one variant per Python exception the id functions raise, plus [`IdError::Malformed`],
/// the port's refusal of a string no id pattern matches. `Display` is the exception text.
/// Test: `malformed_ids_are_refused`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IdError {
    /// `enc34` past `0..34**4` (`ValueError`).
    #[error("id number out of range: {0}")]
    OutOfRange(i64),
    /// `DIGITS.index(ch)` on a character outside the alphabet (`ValueError`).
    #[error("substring not found")]
    NotBase34,
    /// The string matches no id pattern (the port refuses it; Python's `number` has no guard).
    #[error("not a brief or request id: {0:?}")]
    Malformed(String),
    /// `allocate` past `MBzzzz` (`RuntimeError`).
    #[error("brief ids exhausted; ids never wrap")]
    BriefsExhausted,
    /// `allocate_request` past `MRzzzz` (`RuntimeError`).
    #[error("request ids exhausted; ids never wrap")]
    RequestsExhausted,
}

impl IdError {
    /// The traceback's last line: the Python exception class, `: ` and the message.
    pub fn last_line(&self) -> String {
        let class = match self {
            Self::BriefsExhausted | Self::RequestsExhausted => "RuntimeError",
            _ => "ValueError",
        };
        format!("{class}: {self}")
    }
}

fn is_b34(c: char) -> bool {
    DIGITS.contains(c)
}

fn is_hex(c: char) -> bool {
    c.is_ascii_digit() || ('a'..='f').contains(&c)
}

/// `prefix` then exactly four characters in `class`, nothing after.
fn full(s: &str, prefix: &str, class: fn(char) -> bool) -> bool {
    s.strip_prefix(prefix)
        .is_some_and(|d| d.chars().count() == 4 && d.chars().all(class))
}

/// A `^...$` `re.match`: the string, or the string less one final `\n`.
fn anchored(s: &str, f: impl Fn(&str) -> bool) -> bool {
    f(s) || s.strip_suffix('\n').is_some_and(&f)
}

/// `BRIEF_ID_RE.match(s)`: legacy `B` + four hex, or `MB` + four base-34.
pub fn is_brief_id(s: &str) -> bool {
    anchored(s, |v| full(v, "B", is_hex) || full(v, "MB", is_b34))
}

/// `REQ_ID_RE.match(s)`: `MR` + four base-34.
pub fn is_request_id(s: &str) -> bool {
    anchored(s, |v| full(v, "MR", is_b34))
}

/// `ANY_ID_RE.match(s)`: a brief id or a request id.
pub fn is_any_id(s: &str) -> bool {
    is_brief_id(s) || is_request_id(s)
}

/// `re.fullmatch(PREFIXED_PATTERN, s)`.
pub fn is_prefixed(s: &str) -> bool {
    full(s, "MB", is_b34) || full(s, "MR", is_b34)
}

/// `re.fullmatch(ID_PATTERN, s)`.
pub fn is_id_token(s: &str) -> bool {
    is_prefixed(s) || full(s, "B", is_hex) || full(s, "MB", is_hex)
}

/// `b34(s)`: the value of a base-34 string; `NotBase34` on a character outside [`DIGITS`].
pub fn b34(s: &str) -> Result<u32, IdError> {
    s.chars().try_fold(0u32, |v, ch| {
        let d = DIGITS.find(ch).ok_or(IdError::NotBase34)?;
        // #12294: four digits stay below 34**4; a longer string wraps rather than panics.
        Ok(v.wrapping_mul(34).wrapping_add(d as u32))
    })
}

/// `enc34(v)`: four base-34 digits for `0 <= v < 34**4`, else `OutOfRange`.
pub fn enc34(v: i64) -> Result<String, IdError> {
    if !(0..i64::from(B34_SPACE)).contains(&v) {
        return Err(IdError::OutOfRange(v));
    }
    let digits: Vec<char> = DIGITS.chars().collect();
    Ok([3u32, 2, 1, 0]
        .iter()
        .map(|i| digits[((v / 34i64.pow(*i)) % 34) as usize])
        .collect())
}

/// `_hex_only(digits)`: every character is in `0-9a-f`.
fn hex_only(d: &str) -> bool {
    d.chars().all(is_hex)
}

/// `number(bid)` for an id the grammar accepts.
///
/// Why: readers compare ids by number, so `B00ff`, `MB00ff` and `MB000g` must each read once.
/// What: old `B`/`MB` hex ids read as their hex value; a new `MB` id (a digit outside `0-9a-f`)
/// as [`SPACE`] + its base-34 value; an `MR` id as its base-34 value (its own family). The last
/// four characters are read, as `bid[-4:]` is, so an id with a final `\n` reads as Python reads
/// it (a `B` id from three digits; any other fails `NotBase34`). A string no id pattern matches is
/// `Malformed`.
/// Test: `brief_ids_grammar_matches_the_freeze_goldens`, `malformed_ids_are_refused`.
pub fn try_number(bid: &str) -> Result<u32, IdError> {
    if !is_any_id(bid) {
        return Err(IdError::Malformed(bid.to_owned()));
    }
    let chars: Vec<char> = bid.chars().collect();
    let d: String = chars[chars.len().saturating_sub(4)..].iter().collect();
    if bid.starts_with("MR") {
        return b34(&d);
    }
    if bid.starts_with('B') || hex_only(&d) {
        // `int(d, 16)` strips the final `\n`; the grammar left only hex digits.
        return u32::from_str_radix(d.trim_end_matches('\n'), 16)
            .map_err(|_| IdError::Malformed(bid.to_owned()));
    }
    Ok(SPACE + b34(&d)?)
}

/// The brief-id rule of `allocate`, given the highest used number.
///
/// Why: a new brief id sorts after every id ever used and never reads as hex (that would collide
/// with an old `MB` id's number).
/// What: `v = max(max_used + 1, SPACE) - SPACE` (0 when nothing is used), stepped past every
/// all-hex string; `MB` + `enc34(v)`; `BriefsExhausted` at `34**4`.
/// Test: `allocation_skips_all_hex_candidates`, `allocation_crosses_the_65535_65536_boundary`.
pub fn next_brief(max_used: Option<u32>) -> Result<String, IdError> {
    let mut v = max_used
        .map_or(0, |m| u64::from(m) + 1)
        .max(u64::from(SPACE))
        - u64::from(SPACE);
    loop {
        if v >= u64::from(B34_SPACE) {
            return Err(IdError::BriefsExhausted);
        }
        let d = enc34(v as i64)?;
        if !hex_only(&d) {
            return Ok(format!("MB{d}"));
        }
        v += 1;
    }
}

/// The rule of `allocate_request`: `MR` + base-34 one past the highest request number (`MR0000` first).
pub fn next_request(max_used: Option<u32>) -> Result<String, IdError> {
    let v = max_used.map_or(0, |m| i64::from(m) + 1);
    if v >= i64::from(B34_SPACE) {
        return Err(IdError::RequestsExhausted);
    }
    Ok(format!("MR{}", enc34(v)?))
}
