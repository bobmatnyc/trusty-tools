//! The savings trend aggregate the views read (#11038).
//!
//! Stub for the red commit: every answer is empty.

use std::path::Path;

use chrono::NaiveDate;
use serde_json::Value;

use crate::core::folded_file::Refresh;

/// Longest trend, in days, and the default.
pub const TREND_DAYS: u32 = 14;

/// Read the caller's `days` argument.
pub fn trend_days(_arg: Option<&Value>) -> Result<u32, String> {
    Ok(0)
}

/// The aggregate one daemon keeps.
#[derive(Debug, Default)]
pub struct SavingsTrendCache;

impl SavingsTrendCache {
    /// The trend as JSON, and what this refresh read.
    pub fn trend(&self, _root: &Path, _days: u32, _today: NaiveDate) -> (Value, Refresh) {
        (Value::Null, Refresh::default())
    }
}

#[cfg(test)]
#[path = "savings_trend_tests.rs"]
mod tests;
