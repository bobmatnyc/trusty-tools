//! The switch of exact lookup, off by default (#14232).
//!
//! Why: recall must not change for anyone until the operator asks for it, and
//! a test must be able to turn it on without touching the process environment.
//! What: each opened palace has its own switch, read from
//! [`EXACT_LOOKUP_ENV`] at open and settable later. A request can override it.
//! Test: `only_a_clear_yes_turns_the_switch_on`,
//! `with_the_switch_off_recall_is_unchanged`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::engine::retrieval::handle::PalaceHandle;

/// Environment variable that turns exact lookup on for palaces opened after
/// it is set: `1`, `true` or `on`.
pub const EXACT_LOOKUP_ENV: &str = "TRUSTY_MEMORY_EXACT_LOOKUP";

/// Whether [`EXACT_LOOKUP_ENV`] turns exact lookup on in this process.
///
/// Why: the daemon, the prompt hook and trusty-mpm are separate processes. All
/// decide here, so one setting can never mean two things.
/// Test: `only_a_clear_yes_turns_the_switch_on`,
/// `a_failed_search_is_said_only_with_the_switch_on`.
pub fn exact_lookup_configured() -> bool {
    parse(std::env::var(EXACT_LOOKUP_ENV).ok().as_deref())
}

/// The switch a palace opens with.
pub(in crate::engine::retrieval) fn switch_from_env() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(exact_lookup_configured()))
}

/// `true` only for a clear yes; an unknown value is named in the log and off.
fn parse(value: Option<&str>) -> bool {
    let value = value.map(|v| v.trim().to_ascii_lowercase());
    match value.as_deref() {
        Some("1" | "true" | "on") => true,
        None | Some("" | "0" | "false" | "off") => false,
        Some(other) => {
            tracing::warn!("{EXACT_LOOKUP_ENV}={other} is not a yes or a no; exact lookup is off");
            false
        }
    }
}

impl PalaceHandle {
    /// Whether recalls of this palace look up exact numbers and names.
    pub fn exact_lookup_enabled(&self) -> bool {
        self.exact_lookup.load(Ordering::Relaxed)
    }

    /// Turn exact lookup on or off for this opened palace.
    /// Test: `with_the_switch_off_recall_is_unchanged`.
    pub fn set_exact_lookup(&self, on: bool) {
        self.exact_lookup.store(on, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod switch_tests {
    use super::parse;

    #[test]
    fn only_a_clear_yes_turns_the_switch_on() {
        for (value, want) in [
            (None, false),
            (Some(""), false),
            (Some("0"), false),
            (Some("off"), false),
            (Some("maybe"), false),
            (Some("1"), true),
            (Some(" TRUE "), true),
            (Some("on"), true),
        ] {
            assert_eq!(parse(value), want, "{value:?}");
        }
    }
}
