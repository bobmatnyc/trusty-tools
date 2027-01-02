//! What Python cannot encode, refused by the write commands of `dashboard-db` (#14221).
//!
//! Why: Python holds a lone surrogate in a `str` and fails when it encodes
//! the file, does not convert an integer past 4,300 digits, and checks `NaN`
//! as a float. A write command must refuse what Python refuses. Every reader
//! and every other writer of this store keeps its behaviour.
//! What: [`PyStore::for_write_command`] makes a store strict. A strict store
//! decodes with [`loads_strict`], so a lone surrogate, in the given data or in
//! a stored document, travels as its mark and Python's checks run on it as on
//! any other character; the commit and the prune log refuse a text that still
//! holds one ([`PyStore::encode_error`]).
//! Test: `every_write_command_refuses_a_lone_surrogate`,
//! `every_write_command_refuses_an_integer_past_4300_digits`,
//! `a_non_finite_number_is_not_null_to_the_schema`,
//! `a_stored_lone_surrogate_is_read_as_before_and_stops_a_write_that_keeps_it`.

use std::sync::atomic::Ordering::Relaxed;

use serde_json::Value;

use super::PyStore;
use super::jsonl::to_json;
use crate::pyjson_load::{PyValue, loads, loads_strict, lone_unit};

impl PyStore {
    /// This store for one write command. `lone` tells that the command line
    /// held bytes that are not UTF-8, which Python reads as lone surrogates.
    #[must_use]
    pub(crate) fn for_write_command(mut self, lone: bool) -> Self {
        self.strict = true;
        self.lone = lone.into();
        self
    }

    /// `json.loads(text)` as this store's command needs it; the error is `str(e)`.
    pub(crate) fn loads(&self, text: &str) -> Result<PyValue, String> {
        if !self.strict {
            return loads(text).map_err(|e| e.py_str());
        }
        let (value, lone) = loads_strict(text)?;
        self.lone.fetch_or(lone, Relaxed);
        Ok(value)
    }

    /// `str(e)` of the `UnicodeEncodeError` that `text.encode("utf-8")` raises.
    pub(crate) fn encode_error(&self, text: &str) -> Option<String> {
        if !self.lone.load(Relaxed) {
            return None;
        }
        let units: Vec<Option<u32>> = text.chars().map(lone_unit).collect();
        let at = units.iter().position(Option::is_some)?;
        let run = units[at..].iter().take_while(|u| u.is_some()).count();
        let what = match (run, units[at]) {
            (1, Some(u)) => format!("character '\\u{u:04x}' in position {at}"),
            _ => format!("characters in position {at}-{}", at + run - 1),
        };
        Some(format!(
            "'utf-8' codec can't encode {what}: surrogates not allowed"
        ))
    }

    /// `text` as Python's stderr prints it: a lone surrogate as `\udXXX`.
    pub(crate) fn stderr_text(&self, text: String) -> String {
        if !self.lone.load(Relaxed) {
            return text;
        }
        text.chars()
            .map(|c| lone_unit(c).map_or_else(|| c.to_string(), |u| format!("\\u{u:04x}")))
            .collect()
    }

    /// `v` for the schema check; only a strict store tells a non-finite float from `null`.
    pub(crate) fn schema_value(&self, v: &PyValue) -> Value {
        to_json(v, self.strict)
    }
}
