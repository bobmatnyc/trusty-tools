//! The sandbox-only fixed clock behind the date line (#14169).
//!
//! Why: a rerun of a recorded turn must be dated at that turn, and a live
//! assistant must never be.
//! What: the pure [`fixed_or`] rule, the date line read with the two
//! variables set (serial, restored on drop), and an ask refused on a bad one.
//! Test: this module IS the test surface.

use std::ffi::OsStr;
use std::sync::Arc;

use chrono::{DateTime, Utc};

use super::{Scripted, empty_servers, instance, text};
use crate::ask::prompt_clock::{ASK_NOW_ENV, fixed_or};
use crate::ask::{AskEngine, AskError, AskOrigin};
use crate::channels::credentials::test_env::EnvVarGuard;

/// A fixed instant at midday UTC, so every zone from UTC-11 to UTC+11 shares its date.
const FIXED: &str = "2025-03-05T12:00:00Z";

/// The real clock the rule falls back to in these tests.
fn real() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2030-01-01T00:00:00Z")
        .expect("instant")
        .with_timezone(&Utc)
}

/// Why: only `TRUSTY_SANDBOX=1` admits a fixed instant; any other value,
/// or none, keeps the real clock.
#[test]
fn a_fixed_instant_is_used_only_in_a_sandbox() {
    let fixed = Some(OsStr::new(FIXED));
    let at = fixed_or(Some(OsStr::new("1")), fixed, real()).expect("instant");
    assert_eq!(at.to_rfc3339(), "2025-03-05T12:00:00+00:00");
    for sandbox in [None, Some("0"), Some("true"), Some("")] {
        assert_eq!(fixed_or(sandbox.map(OsStr::new), fixed, real()), Ok(real()));
    }
    // An offset is converted, never dropped.
    let offset = fixed_or(
        Some(OsStr::new("1")),
        Some(OsStr::new("2025-03-05T07:00:00-05:00")),
        real(),
    )
    .expect("instant");
    assert_eq!(offset.to_rfc3339(), "2025-03-05T12:00:00+00:00");
}

/// Why: #14169 — in a sandbox a set but bad or empty value is an error, never
/// the real clock; unset keeps real time, and outside a sandbox it is ignored.
#[test]
fn an_unparsable_instant_is_an_error_in_a_sandbox() {
    for value in ["", "tomorrow", "2025-03-05", "2025-03-05 12:00"] {
        let at = fixed_or(Some(OsStr::new("1")), Some(OsStr::new(value)), real());
        assert!(at.is_err(), "{value:?} gave {at:?}");
        let live = fixed_or(Some(OsStr::new("0")), Some(OsStr::new(value)), real());
        assert_eq!(live, Ok(real()), "{value:?}");
    }
    assert_eq!(fixed_or(Some(OsStr::new("1")), None, real()), Ok(real()));
}

/// Why: #14169 — a rerun whose recorded instant is unusable must not be
/// answered and scored against the rerun's day; the model is never asked.
#[tokio::test]
#[serial_test::serial]
async fn an_ask_with_an_unparsable_instant_is_refused() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let _sandbox = EnvVarGuard::set("TRUSTY_SANDBOX", "1");
    let _now = EnvVarGuard::set(ASK_NOW_ENV, "2025-03-05 12:00");
    let script = Arc::new(Scripted::new(vec![text("Tomorrow is Thursday.")]));
    let llm: Arc<dyn trusty_code::llm::InferenceAdapter> = script.clone();
    let err = AskEngine::new(home, llm)
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(Some(AskOrigin::Cli))
        .ask("What day is tomorrow?")
        .await
        .expect_err("the ask is refused");
    assert!(matches!(err, AskError::SandboxClock(_)), "{err}");
    assert!(script.requests().is_empty(), "the model was asked");
}

/// Why: the seam is the date line the engine builds, not a side function.
#[test]
#[serial_test::serial]
fn the_date_line_reads_the_fixed_instant_in_a_sandbox() {
    let sandbox = EnvVarGuard::set("TRUSTY_SANDBOX", "1");
    let _now = EnvVarGuard::set(ASK_NOW_ENV, FIXED);
    let line = crate::ask::profile_time_line();
    assert!(line.contains("Wednesday, 2025-03-05"), "{line}");
    drop(sandbox);
    let _off = EnvVarGuard::set("TRUSTY_SANDBOX", "0");
    let live = crate::ask::profile_time_line();
    assert!(!live.contains("2025-03-05"), "{live}");
}
