//! Tests for `ta plan` (#12835).
//!
//! Why: the rules, the DST handling and the store are pure or file-local, so
//! they are tested in process against a temporary store; the CLI's exit
//! codes and JSON are tested against the built binary in `tests/plan_cli.rs`.
//! Test: this module IS the test surface.

// #12836: the agent, the runner loop and the tick.
mod agent_tests;
// #13389: what a reinstall keeps, and when it refuses.
mod agent_env_tests;
// #12837: missed runs after downtime.
mod catchup_tests;
// #12800: the optional check of a plan: its flags, its mail look, its records
// and its tick.
mod check_cli_tests;
mod check_mail_tests;
// #12800: the Slack check: its look, its record and its tick.
mod check_slack_store_tests;
mod check_slack_tests;
mod check_slack_tick_tests;
mod check_store_tests;
mod check_tick_tests;
mod cli_tests;
// #13876: a turn the daemon finished and the tick did not hear about.
mod late_reply_tests;
// #13141: loading the agent, against a fake launchctl.
mod load_tests;
// #14119: a plan resumed after its slot passed.
mod resume_tests;
mod rule_tests;
mod run_tests;
mod store_tests;
mod tick_tests;

use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};

/// A UTC instant from `YYYY-MM-DDTHH:MM:SSZ`.
fn utc(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .expect("rfc3339")
        .with_timezone(&Utc)
}

/// A local date and time.
fn local(y: i32, m: u32, d: u32, h: u32, min: u32) -> NaiveDateTime {
    NaiveDate::from_ymd_opt(y, m, d)
        .and_then(|day| day.and_hms_opt(h, min, 0))
        .expect("valid local time")
}

/// `words` as owned argv.
fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| (*w).to_string()).collect()
}
