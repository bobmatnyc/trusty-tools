//! Once-a-minute log budget for a refused corpus reopen (#12819).
//!
//! Why: while one corpus open ran past its timeout, every query against that
//! index logged the refusal again — about 168 lines in six minutes for one
//! index. The first line says everything the next hundred do.
//! What: [`first_in_window`] answers `true` for the first refusal of a key in
//! each [`WINDOW`], so the caller logs it and demotes the rest to `debug`.
//! Test: `refusal_log::tests::one_line_per_key_per_window`.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How long a key stays quiet after its logged refusal.
pub(crate) const WINDOW: Duration = Duration::from_secs(60);

fn last_logged() -> &'static Mutex<HashMap<String, Instant>> {
    static LAST: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    LAST.get_or_init(|| Mutex::new(HashMap::new()))
}

/// `true` when `key` (an index id) has not logged a refusal in the last
/// [`WINDOW`]; records the time when it answers `true`.
pub(crate) fn first_in_window(key: &str) -> bool {
    let mut last = last_logged().lock().unwrap_or_else(|e| e.into_inner());
    first_in_window_at(&mut last, key, Instant::now())
}

fn first_in_window_at(last: &mut HashMap<String, Instant>, key: &str, now: Instant) -> bool {
    match last.get(key) {
        Some(&at) if now.saturating_duration_since(at) < WINDOW => false,
        _ => {
            last.insert(key.to_string(), now);
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why (#12819 AC3): a refused reopen logs at most once per index per
    /// minute. What: three refusals inside the window log once, another key
    /// logs on its own, and the window's end lets the key log again.
    /// Test: this test.
    #[test]
    fn one_line_per_key_per_window() {
        let mut last = HashMap::new();
        let start = Instant::now();
        assert!(first_in_window_at(&mut last, "a", start));
        assert!(!first_in_window_at(
            &mut last,
            "a",
            start + Duration::from_secs(1)
        ));
        assert!(!first_in_window_at(
            &mut last,
            "a",
            start + Duration::from_secs(59)
        ));
        assert!(first_in_window_at(
            &mut last,
            "b",
            start + Duration::from_secs(1)
        ));
        assert!(first_in_window_at(&mut last, "a", start + WINDOW));
    }
}
