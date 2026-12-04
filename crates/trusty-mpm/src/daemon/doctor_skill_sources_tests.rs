//! Tests for the `skill_sources` doctor row (#10184).

use chrono::{DateTime, Duration, Utc};

use super::*;
use crate::core::skill_sources::{SourceState, SourcesState};

fn spec(name: &str) -> SkillSourceSpec {
    SkillSourceSpec {
        name: name.into(),
        url: format!("https://example.invalid/{name}.git"),
        git_ref: None,
        path: None,
        unknown_keys: Vec::new(),
    }
}

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-01-10T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn synced(hours_ago: i64) -> SourceState {
    let at = (now() - Duration::hours(hours_ago)).to_rfc3339();
    SourceState {
        url: "https://example.invalid/team.git".into(),
        last_attempt: Some(at.clone()),
        last_success: Some(at),
        commit: Some("0123456789abcdef0123".into()),
        skills: vec!["a".into(), "b".into()],
        ..SourceState::default()
    }
}

fn state(entries: &[(&str, SourceState)]) -> SourcesState {
    SourcesState {
        sources: entries
            .iter()
            .map(|(n, s)| ((*n).to_owned(), s.clone()))
            .collect(),
    }
}

fn run(specs: Vec<SkillSourceSpec>, st: SourcesState) -> DoctorCheck {
    build_check(Ok(specs), Ok(st), now())
}

#[test]
fn no_sources_is_ok() {
    let check = run(Vec::new(), SourcesState::default());
    assert_eq!(check.status, CheckStatus::Ok);
    assert_eq!(check.name, "skill_sources");
}

#[test]
fn a_fresh_source_is_ok_and_named() {
    let check = run(vec![spec("team")], state(&[("team", synced(1))]));
    assert_eq!(check.status, CheckStatus::Ok, "{}", check.message);
    assert!(check.message.contains("team"), "{}", check.message);
    assert!(
        check.message.contains("commit 0123456789ab"),
        "{}",
        check.message
    );
    assert!(check.message.contains("2 skill(s)"), "{}", check.message);
}

#[test]
fn a_never_synced_source_warns() {
    let check = run(vec![spec("team")], SourcesState::default());
    assert_eq!(check.status, CheckStatus::Warn);
    assert!(check.message.contains("never synced"), "{}", check.message);
}

#[test]
fn a_failed_last_attempt_warns() {
    let mut src = synced(1);
    src.last_error = Some("git: fatal: unable to access".into());
    let check = run(vec![spec("team")], state(&[("team", src)]));
    assert_eq!(check.status, CheckStatus::Warn);
    assert!(check.message.contains("FAILED"), "{}", check.message);
}

#[test]
fn a_stale_source_warns() {
    let check = run(
        vec![spec("team")],
        state(&[("team", synced(STALE_AFTER_HOURS + 1))]),
    );
    assert_eq!(check.status, CheckStatus::Warn);
    assert!(check.message.contains("STALE"), "{}", check.message);
}

#[test]
fn a_clash_loser_warns() {
    let mut loser = synced(1);
    loser.shadowed = vec![("shared".into(), "team".into())];
    let check = run(
        vec![spec("team"), spec("other")],
        state(&[("team", synced(1)), ("other", loser)]),
    );
    assert_eq!(check.status, CheckStatus::Warn);
    assert!(
        check
            .message
            .contains("skill `shared` shadowed by earlier source `team`"),
        "{}",
        check.message
    );
}

#[test]
fn an_operator_skip_warns() {
    let mut src = synced(1);
    src.skipped_operator = vec!["mine".into()];
    let check = run(vec![spec("team")], state(&[("team", src)]));
    assert_eq!(check.status, CheckStatus::Warn);
    assert!(
        check.message.contains("operator-authored"),
        "{}",
        check.message
    );
}

#[test]
fn an_invalid_source_warns() {
    let mut bad = spec("team");
    bad.url = "ext::sh".into();
    let check = run(vec![bad], SourcesState::default());
    assert_eq!(check.status, CheckStatus::Warn);
    assert!(
        check.message.contains("invalid skill source"),
        "{}",
        check.message
    );
}

#[test]
fn an_invalid_source_never_prints_url_credentials() {
    // #10184: a hand-edited url with a token must not reach the doctor row.
    let mut bad = spec("team");
    bad.url = "https://user:s3cr3t@example.invalid/team.git".into();
    let check = run(vec![bad], SourcesState::default());
    assert_eq!(check.status, CheckStatus::Warn);
    assert!(!check.message.contains("s3cr3t"), "{}", check.message);
    assert!(check.message.contains("team"), "{}", check.message);
}
