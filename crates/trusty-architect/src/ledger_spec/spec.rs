//! The id side of `ledger_spec_check.py`: invariant ids read from the spec
//! and from test names (#12298).
//!
//! Why: the script's own checks are two regexes and Python `int()`; the crate
//! takes no `regex` dependency, so both are matched by hand on the shared
//! [`crate::pystr`] classes.
//! What: [`spec_ids`] is `sorted({int(n) for n in INV_RE.findall(text)})` for
//! `INV_RE = ^- \*\*L-(\d+)\b` under `re.M`; [`test_id`] is
//! `int(TEST_RE.match(name).group(1))` for `TEST_RE = ^test_L_(\d+)_`.
//! Test: `ledger_spec_golden_replays_against_the_port` (the
//! `spec-line-shapes`, `suffix-id-and-duplicate` and `stale` cases),
//! `int_limit_matches_python`.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::fmt;

use crate::pystr::{digit_value, is_word};

/// Python's default `int()` limit on decimal digits (`sys.get_int_max_str_digits()`, 3.11+).
pub const INT_MAX_STR_DIGITS: usize = 4300;

/// The spec line prefix `INV_RE` anchors at a line start.
const INV_PREFIX: &str = "- **L-";
/// The test name prefix `TEST_RE` anchors at the name start.
const TEST_PREFIX: &str = "test_L_";

/// An invariant number as Python's `int()` reads it and `f"{n}"` prints it.
///
/// Why: Python ints have no size limit below [`INT_MAX_STR_DIGITS`], so a
/// fixed-width integer would wrap where the script does not.
/// What: the ASCII digits with leading zeros dropped (`"0"` for zero),
/// ordered by length, then text, which is numeric order.
/// Test: `int_limit_matches_python`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct InvariantId(String);

/// `int()` refused a run of digits past [`INT_MAX_STR_DIGITS`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "Exceeds the limit ({INT_MAX_STR_DIGITS} digits) for integer string conversion: value has \
     {digits} digits; use sys.set_int_max_str_digits() to increase the limit"
)]
pub struct IntLimit {
    /// How many digits the run had.
    pub digits: usize,
}

impl InvariantId {
    /// `int(s)` for a non-empty run of `\d` characters (any Unicode `Nd` digit).
    pub fn from_digits(digits: &[char]) -> Result<Self, IntLimit> {
        if digits.len() > INT_MAX_STR_DIGITS {
            return Err(IntLimit {
                digits: digits.len(),
            });
        }
        let ascii: String = digits
            .iter()
            .filter_map(|c| digit_value(*c))
            .filter_map(|d| char::from_digit(d, 10))
            .skip_while(|c| *c == '0')
            .collect();
        Ok(Self(if ascii.is_empty() {
            "0".to_owned()
        } else {
            ascii
        }))
    }

    /// The decimal text Python prints for the number.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Ord for InvariantId {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0
            .len()
            .cmp(&other.0.len())
            .then_with(|| self.0.cmp(&other.0))
    }
}

impl PartialOrd for InvariantId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for InvariantId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The maximal run of `\d` characters at the start of `chars`.
fn digit_run(chars: &[char]) -> &[char] {
    let n = chars
        .iter()
        .take_while(|c| digit_value(**c).is_some())
        .count();
    &chars[..n]
}

/// Why: the spec's invariant ids are the left side of every check.
/// What: every line of `text` (already read with universal newlines, so
/// `\n` is the only line break) that starts `- **L-` then one or more `\d`
/// characters not followed by a `\w` character gives one id; `\d+` cannot
/// backtrack past a digit, so only the maximal run can match. Ids are
/// de-duplicated and sorted numerically. A run past the `int()` limit is the
/// `ValueError` the script raises.
/// Test: `ledger_spec_golden_replays_against_the_port` (`spec-line-shapes`).
pub fn spec_ids(text: &str) -> Result<Vec<InvariantId>, IntLimit> {
    let mut ids = BTreeSet::new();
    for line in text.split('\n') {
        let Some(rest) = line.strip_prefix(INV_PREFIX) else {
            continue;
        };
        let chars: Vec<char> = rest.chars().collect();
        let run = digit_run(&chars);
        if run.is_empty() || chars.get(run.len()).is_some_and(|c| is_word(*c)) {
            continue;
        }
        ids.insert(InvariantId::from_digits(run)?);
    }
    Ok(ids.into_iter().collect())
}

/// Why: a test guards the invariant its name carries.
/// What: `Ok(Some(id))` when `name` starts `test_L_`, then one or more `\d`
/// characters, then `_`; `Ok(None)` otherwise; the `int()` limit as above.
/// Test: `ledger_spec_golden_replays_against_the_port` (`stale`).
pub fn test_id(name: &str) -> Result<Option<InvariantId>, IntLimit> {
    let Some(rest) = name.strip_prefix(TEST_PREFIX) else {
        return Ok(None);
    };
    let chars: Vec<char> = rest.chars().collect();
    let run = digit_run(&chars);
    if run.is_empty() || chars.get(run.len()) != Some(&'_') {
        return Ok(None);
    }
    InvariantId::from_digits(run).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    // #12298: Python 3.11+ `int()` refuses more than 4300 digits; leading zeros count.
    #[test]
    fn int_limit_matches_python() {
        let at: Vec<char> = std::iter::once('1')
            .chain(std::iter::repeat_n('0', INT_MAX_STR_DIGITS - 1))
            .collect();
        assert_eq!(
            InvariantId::from_digits(&at).map(|i| i.as_str().len()),
            Ok(INT_MAX_STR_DIGITS)
        );
        let over: Vec<char> = std::iter::repeat_n('0', INT_MAX_STR_DIGITS + 1).collect();
        assert_eq!(
            InvariantId::from_digits(&over),
            Err(IntLimit {
                digits: INT_MAX_STR_DIGITS + 1
            })
        );
        assert_eq!(
            InvariantId::from_digits(&['0', '0']).map(|i| i.to_string()),
            Ok("0".to_owned())
        );
        let line = format!("- **L-{}\n", "9".repeat(INT_MAX_STR_DIGITS + 1));
        assert!(spec_ids(&line).is_err());
        assert!(InvariantId::from_digits(&['1', '0']).ok() > InvariantId::from_digits(&['9']).ok());
    }
}
