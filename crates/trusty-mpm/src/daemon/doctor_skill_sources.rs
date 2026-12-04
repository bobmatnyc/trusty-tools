//! `tm doctor` git skill-source probe (#10184).
//!
//! Why: a source that stopped syncing leaves its skills frozen with no signal,
//! and a skill name two sources share silently loads only one of them.
//! What: [`check_skill_sources`] lists every `[skills.sources.<name>]` entry
//! with its last successful sync, commit and skill count. `Warn` for an
//! invalid entry, a source never synced, a last attempt that failed, a sync
//! older than [`STALE_AFTER_HOURS`], a clash a later source lost, or a skill
//! skipped for an operator-authored one. Offline: it reads config and the
//! state file, never the remote. Never `Fail`.
//! Test: `doctor_skill_sources_tests.rs`.

use std::path::Path;

use chrono::{DateTime, Utc};

use crate::core::doctor::{CheckStatus, DoctorCheck};
use crate::core::skill_sources::{
    STALE_AFTER_HOURS, SkillSourceSpec, SourcesState, load_sources, load_state, redact_url,
};

/// The check's name, as `tm doctor --json` reports it.
const NAME: &str = "skill_sources";

/// Probe the sources configured under the tm root `root`.
///
/// Test: `build_check` cases in `doctor_skill_sources_tests.rs`.
pub(super) fn check_skill_sources(root: &Path) -> DoctorCheck {
    let specs = load_sources(root).map_err(|e| e.to_string());
    let state = load_state(root).map_err(|e| e.to_string());
    build_check(specs, state, Utc::now())
}

/// Fold config and state into one verdict (pure).
///
/// Test: `no_sources_is_ok`, `a_fresh_source_is_ok_and_named`,
/// `a_never_synced_source_warns`, `a_failed_last_attempt_warns`,
/// `a_stale_source_warns`, `a_clash_loser_warns`, `an_invalid_source_warns`,
/// `an_operator_skip_warns`, `an_invalid_source_never_prints_url_credentials`.
pub(super) fn build_check(
    specs: Result<Vec<SkillSourceSpec>, String>,
    state: Result<SourcesState, String>,
    now: DateTime<Utc>,
) -> DoctorCheck {
    let specs = match specs {
        Ok(specs) => specs,
        Err(e) => {
            return DoctorCheck::new(
                NAME,
                CheckStatus::Warn,
                format!("skill sources in config.toml could not be read: {e}"),
            );
        }
    };
    if specs.is_empty() {
        return DoctorCheck::new(
            NAME,
            CheckStatus::Ok,
            "no git skill sources configured ([skills.sources.<name>] in config.toml)",
        );
    }
    let (state, mut warn) = match state {
        Ok(state) => (state, false),
        Err(e) => {
            return DoctorCheck::new(
                NAME,
                CheckStatus::Warn,
                format!("skill source sync state could not be read: {e}"),
            );
        }
    };
    let mut lines = Vec::new();
    for spec in &specs {
        // #10184: a hand-edited url may carry a credential; never print it.
        let label = format!("{} ({})", spec.name, redact_url(&spec.url));
        if let Err(e) = spec.validate() {
            warn = true;
            lines.push(format!("{label}: {e}"));
            continue;
        }
        let Some(src) = state.sources.get(&spec.name) else {
            warn = true;
            lines.push(format!("{label}: never synced — run `tm skills sync`"));
            continue;
        };
        let mut line = match src.last_success.as_deref() {
            None => {
                warn = true;
                format!("{label}: never synced successfully")
            }
            Some(at) => {
                let age = DateTime::parse_from_rfc3339(at)
                    .map(|t| now.signed_duration_since(t).num_hours())
                    .unwrap_or(i64::MAX);
                let commit = src
                    .commit
                    .as_deref()
                    .map_or("unknown", |c| c.get(..12).unwrap_or(c));
                let mut s = format!(
                    "{label}: synced {at}, commit {commit}, {} skill(s)",
                    src.skills.len()
                );
                if age >= STALE_AFTER_HOURS {
                    warn = true;
                    s.push_str(&format!(" — STALE (over {STALE_AFTER_HOURS}h old)"));
                }
                s
            }
        };
        if let Some(err) = &src.last_error {
            warn = true;
            let at = src.last_attempt.as_deref().unwrap_or("unknown time");
            line.push_str(&format!(" — last attempt at {at} FAILED: {err}"));
        }
        for (skill, winner) in &src.shadowed {
            warn = true;
            line.push_str(&format!(
                " — skill `{skill}` shadowed by earlier source `{winner}` (first-registered wins)"
            ));
        }
        for skill in &src.skipped_operator {
            warn = true;
            line.push_str(&format!(
                " — skill `{skill}` skipped: an operator-authored skill holds the name"
            ));
        }
        lines.push(line);
    }
    let status = if warn {
        CheckStatus::Warn
    } else {
        CheckStatus::Ok
    };
    DoctorCheck::new(NAME, status, lines.join("; "))
}

#[cfg(test)]
#[path = "doctor_skill_sources_tests.rs"]
mod tests;
