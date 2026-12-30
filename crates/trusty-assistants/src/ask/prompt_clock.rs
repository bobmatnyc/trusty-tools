//! The instant an ask's date line names: now, or a fixed one in a sandbox
//! (#14169).
//!
//! Why: a recorded turn rerun in a sandbox must see the date and time it was
//! first asked at, or relative dates ("tomorrow", "remind me at 9") resolve
//! against the rerun's day.
//! What: [`now`] reads [`ASK_NOW_ENV`] only when `TRUSTY_SANDBOX` is exactly
//! `1` (trusty-common's [`sandbox_flag_set`]). Its value is an RFC 3339
//! instant. Outside a sandbox the variable is ignored with a warning; a value
//! that does not parse is warned about and real time is used. The decision
//! itself is the pure [`fixed_or`].
//! Test: `super::tests::prompt_clock_tests` — the whole module.

use std::ffi::OsStr;

use chrono::{DateTime, Utc};
use trusty_common::credentials::{SANDBOX_ENV_VAR, sandbox_flag_set};

/// The variable naming the fixed instant, honoured only in a sandbox.
pub const ASK_NOW_ENV: &str = "TA_ASK_NOW";

/// The instant the date line uses for this process: [`fixed_or`] over the
/// process environment and the real clock.
/// Test: `super::tests::prompt_clock_tests::the_date_line_reads_the_fixed_instant_in_a_sandbox`.
pub fn now() -> DateTime<Utc> {
    let sandbox = std::env::var_os(SANDBOX_ENV_VAR);
    let fixed = std::env::var_os(ASK_NOW_ENV);
    fixed_or(sandbox.as_deref(), fixed.as_deref(), Utc::now())
}

/// The fixed instant in `fixed` when `sandbox` is the sandbox flag, else `real`.
///
/// Why: a fixed clock on a live assistant would date every answer wrongly, so
/// only a sandbox may set one.
/// What: `fixed` parsed as RFC 3339 and converted to UTC when `sandbox` is
/// exactly `1`; `real` when `fixed` is absent or empty, outside a sandbox
/// (warned), or unparsable (warned, the value never logged).
/// Test: `super::tests::prompt_clock_tests::a_fixed_instant_is_used_only_in_a_sandbox`,
/// `super::tests::prompt_clock_tests::an_unparsable_instant_falls_back_to_real_time`.
pub fn fixed_or(
    sandbox: Option<&OsStr>,
    fixed: Option<&OsStr>,
    real: DateTime<Utc>,
) -> DateTime<Utc> {
    let Some(value) = fixed.filter(|v| !v.is_empty()) else {
        return real;
    };
    if !sandbox_flag_set(sandbox) {
        tracing::warn!("ask: {ASK_NOW_ENV} is set outside a sandbox and is ignored");
        return real;
    }
    match value.to_str().map(DateTime::parse_from_rfc3339) {
        Some(Ok(at)) => at.with_timezone(&Utc),
        _ => {
            tracing::warn!("ask: {ASK_NOW_ENV} is not an RFC 3339 instant; real time is used");
            real
        }
    }
}
