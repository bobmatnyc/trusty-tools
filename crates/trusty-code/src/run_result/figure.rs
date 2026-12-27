//! A measured value or the string `"unknown"` (#14139).
//!
//! Why: the run result file and the model-call events must tell a real zero
//! from a figure nobody reported. `Option<T>` writes `null`, and a counter
//! that defaults to `0` hides the gap entirely (#13806).
//! What: [`Figure`] serialises `Known(v)` as `v` and `Unknown` as the JSON
//! string `"unknown"`. It reads back only those two shapes: `null` is refused,
//! and so is any other string for a non-string figure (for a string figure,
//! `"unknown"` itself is the marker). [`Figure::total`] is unknown when any part is unknown;
//! [`Figure::known_part`] sums only the measured parts, a lower bound.
//! Test: `run_result::tests::figure_round_trips_known_and_unknown`,
//! `run_result::tests::figure_refuses_null_and_other_strings`,
//! `run_result::tests::a_total_with_an_unknown_part_is_unknown`.

use serde::de::{Deserializer, Error as _};
use serde::{Deserialize, Serialize, Serializer};

/// The wire marker for a value that was not measured.
pub const UNKNOWN: &str = "unknown";

/// A measured value, or [`UNKNOWN`]. See the module docs.
// #14139: the derived `Default` adds no `T: Default` bound, because the
// default variant carries no `T`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Figure<T> {
    Known(T),
    #[default]
    Unknown,
}

impl<T> From<Option<T>> for Figure<T> {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Unknown, Self::Known)
    }
}

impl<T> Figure<T> {
    /// The value, or `None` when unknown.
    pub fn known(self) -> Option<T> {
        match self {
            Self::Known(value) => Some(value),
            Self::Unknown => None,
        }
    }

    /// Whether the value was measured.
    pub fn is_known(&self) -> bool {
        matches!(self, Self::Known(_))
    }
}

impl<T: Copy + Default + std::ops::Add<Output = T>> Figure<T> {
    /// The sum of `parts`, or `Unknown` when any part is unknown.
    ///
    /// Test: `run_result::tests::a_total_with_an_unknown_part_is_unknown`.
    pub fn total(parts: impl IntoIterator<Item = Figure<T>>) -> Self {
        parts
            .into_iter()
            .try_fold(T::default(), |sum, part| part.known().map(|v| sum + v))
            .map_or(Self::Unknown, Self::Known)
    }

    /// The sum of the measured parts only: a lower bound of [`Self::total`].
    ///
    /// Test: `run_result::tests::a_total_with_an_unknown_part_is_unknown`.
    pub fn known_part(parts: impl IntoIterator<Item = Figure<T>>) -> T {
        parts
            .into_iter()
            .filter_map(Figure::known)
            .fold(T::default(), |sum, v| sum + v)
    }
}

impl<T: Serialize> Serialize for Figure<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Known(value) => value.serialize(serializer),
            Self::Unknown => serializer.serialize_str(UNKNOWN),
        }
    }
}

/// Reads only the exact string [`UNKNOWN`].
struct Marker;

impl<'de> Deserialize<'de> for Marker {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text == UNKNOWN {
            Ok(Marker)
        } else {
            Err(D::Error::custom("not the unknown marker"))
        }
    }
}

/// The two accepted wire shapes; the marker is tried first so a string figure
/// reads `"unknown"` as unknown, not as a value.
#[derive(Deserialize)]
#[serde(untagged)]
enum Repr<T> {
    Marker(Marker),
    Known(T),
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Figure<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match Repr::<T>::deserialize(deserializer)? {
            Repr::Marker(Marker) => Self::Unknown,
            Repr::Known(value) => Self::Known(value),
        })
    }
}
