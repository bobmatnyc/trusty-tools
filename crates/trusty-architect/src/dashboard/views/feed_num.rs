//! Python number arithmetic for the dashboard feed: `int` stays `int`.
//!
//! Why: `dashboard_feed.py` sums JSON numbers into dicts that start at `0`
//! or `0.0`, and its output shows which: a fleet with no sessions writes
//! `"units_24h": 0`, one with sessions `0.0`. `round(x, n)` must round the
//! exact binary value half to even, as CPython does.
//! What: [`Num`] (`int` or `float`), [`add_to`] (`a += b` with Python's
//! `TypeError` for a non-number), [`sum_list`] (`sum(v)`) and [`py_round`]
//! (`round(x, n)`: an `int` is unchanged).
//! Test: `py_round_matches_cpython_half_even`, `feed_matches_python_goldens`.
// #12299: W4b slice 5, dashboard_feed.py's arithmetic.

use super::ViewsError;
use crate::pyjson_load::{PyInt, PyValue};
use crate::pyval::type_name;

/// A Python `int` (bool included) or `float`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Num {
    /// `int`.
    I(i64),
    /// `float`.
    F(f64),
}

impl Num {
    /// The number `v` holds, `None` for a non-number.
    pub(crate) fn of(v: &PyValue) -> Option<Self> {
        match v {
            PyValue::Bool(b) => Some(Self::I(i64::from(*b))),
            PyValue::Int(PyInt::Small(n)) => Some(Self::I(*n)),
            PyValue::Int(PyInt::Big(s)) => s.parse().ok().map(Self::F),
            PyValue::Float(f) => Some(Self::F(*f)),
            _ => None,
        }
    }

    /// `a + b`: `int` when both are.
    #[must_use]
    pub(crate) fn add(self, o: Self) -> Self {
        match (self, o) {
            (Self::I(a), Self::I(b)) => a
                .checked_add(b)
                .map_or_else(|| Self::F(a as f64 + b as f64), Self::I),
            (a, b) => Self::F(a.as_f64() + b.as_f64()),
        }
    }

    /// The value as `f64`.
    pub(crate) fn as_f64(self) -> f64 {
        match self {
            Self::I(n) => n as f64,
            Self::F(f) => f,
        }
    }

    /// `self > o`.
    pub(crate) fn gt(self, o: Self) -> bool {
        match (self, o) {
            (Self::I(a), Self::I(b)) => a > b,
            (a, b) => a.as_f64() > b.as_f64(),
        }
    }

    /// The JSON value.
    pub(crate) fn value(self) -> PyValue {
        match self {
            Self::I(n) => PyValue::Int(PyInt::Small(n)),
            Self::F(f) => PyValue::Float(f),
        }
    }

    fn type_name(self) -> &'static str {
        match self {
            Self::I(_) => "int",
            Self::F(_) => "float",
        }
    }
}

/// `a <op> b` with `TypeError` when `b` is not a number.
///
/// # Errors
/// `TypeError: unsupported operand type(s) for <op>: '<a>' and '<b>'`.
pub(crate) fn add_to(a: Num, b: &PyValue, op: &str) -> Result<Num, ViewsError> {
    Num::of(b).map(|n| a.add(n)).ok_or_else(|| {
        ViewsError::new(
            "TypeError",
            format!(
                "unsupported operand type(s) for {op}: '{}' and '{}'",
                a.type_name(),
                type_name(b)
            ),
        )
    })
}

/// The left operand of `a + b`, with `TypeError` when `a` is not a number.
///
/// # Errors
/// `TypeError` naming both operand types.
pub(crate) fn num_operand(a: &PyValue, b: &PyValue) -> Result<Num, ViewsError> {
    Num::of(a).ok_or_else(|| {
        ViewsError::new(
            "TypeError",
            format!(
                "unsupported operand type(s) for +: '{}' and '{}'",
                type_name(a),
                type_name(b)
            ),
        )
    })
}

/// `sum(v)`: a list of numbers summed from `0`.
///
/// # Errors
/// `TypeError` for a non-iterable or a non-number item.
pub(crate) fn sum_list(v: &PyValue) -> Result<Num, ViewsError> {
    let PyValue::List(items) = v else {
        return Err(ViewsError::new(
            "TypeError",
            format!("'{}' object is not iterable", type_name(v)),
        ));
    };
    items
        .iter()
        .try_fold(Num::I(0), |acc, x| add_to(acc, x, "+"))
}

/// `round(x, digits)`: an `int` is unchanged; a `float` is rounded on its
/// exact binary value, half to even.
pub(crate) fn py_round(x: Num, digits: usize) -> Num {
    let Num::F(f) = x else {
        return x;
    };
    if !f.is_finite() {
        return x;
    }
    // An f64 has at most 1074 fraction digits, so this text is exact.
    let exact = format!("{:.1100}", f.abs());
    let Some((int_part, frac)) = exact.split_once('.') else {
        return x;
    };
    let (keep, rest) = frac.split_at(digits.min(frac.len()));
    let mut ds: Vec<u8> = int_part.bytes().chain(keep.bytes()).collect();
    let first = rest.as_bytes().first().copied().unwrap_or(b'0');
    let tail_zero = rest.bytes().skip(1).all(|b| b == b'0');
    let odd = ds.last().is_some_and(|d| (d - b'0') % 2 == 1);
    if first > b'5' || (first == b'5' && (!tail_zero || odd)) {
        let mut i = ds.len();
        loop {
            if i == 0 {
                ds.insert(0, b'1');
                break;
            }
            i -= 1;
            if ds[i] == b'9' {
                ds[i] = b'0';
            } else {
                ds[i] += 1;
                break;
            }
        }
    }
    let split = ds.len() - keep.len();
    let text = format!(
        "{}{}.{}",
        if f.is_sign_negative() { "-" } else { "" },
        String::from_utf8_lossy(&ds[..split]),
        String::from_utf8_lossy(&ds[split..])
    );
    Num::F(text.trim_end_matches('.').parse().unwrap_or(f))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn py_round_matches_cpython_half_even() {
        // Values from CPython 3.14's round(); 0.125 and 0.375 are exact ties.
        let cases = [
            (0.125, 2, 0.12),
            (0.375, 2, 0.38),
            (2.675, 2, 2.67),
            (1.005, 2, 1.0),
            (0.05, 1, 0.1),
            (12.345, 1, 12.3),
            (9.995, 2, 9.99),
            (99.996, 2, 100.0),
            (-0.125, 2, -0.12),
            (1234.5678, 3, 1234.568),
        ];
        for (x, n, want) in cases {
            assert_eq!(py_round(Num::F(x), n), Num::F(want), "round({x}, {n})");
        }
        assert_eq!(py_round(Num::I(7), 2), Num::I(7));
        assert!(
            matches!(py_round(Num::F(-0.001), 2), Num::F(z) if z == 0.0 && z.is_sign_negative())
        );
    }

    #[test]
    fn add_keeps_int_and_names_a_bad_operand() {
        assert_eq!(Num::I(2).add(Num::I(3)), Num::I(5));
        assert_eq!(Num::I(2).add(Num::F(0.5)), Num::F(2.5));
        let e = add_to(Num::I(0), &PyValue::Str("x".into()), "+=").unwrap_err();
        assert_eq!(
            e.to_string(),
            "TypeError: unsupported operand type(s) for +=: 'int' and 'str'"
        );
    }
}
