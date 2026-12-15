//! Unit tests of the CLI Profiles view (#12717 PR3a-1).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use super::{CHECK_TTL_S, CliProfiles, CliSources};
use crate::clock::FakeClock;
use crate::profiles::{RunReply, Runner};

/// Every check answers "not installed".
struct Missing;

impl Runner for Missing {
    fn run(&self, _: &[String], _: Option<&[(String, String)]>, _: Duration) -> RunReply {
        RunReply::NotFound
    }
}

fn view(file: &Path) -> CliProfiles {
    CliProfiles::new(
        CliSources {
            file: file.to_path_buf(),
            roots: Vec::new(),
            home: Some("/home/x".into()),
            env: Vec::new(),
            runner: Arc::new(Missing),
            ttl: CHECK_TTL_S,
        },
        Arc::new(FakeClock::new(1000.0)),
    )
}

#[test]
fn cli_profiles_unreadable_table_is_the_route_500() {
    let dir = tempfile::tempdir().expect("tempdir");
    match view(&dir.path().join("absent.json")).get(false) {
        Ok(Err(m)) => assert!(!m.is_empty(), "the ProfileError text is kept"),
        other => panic!("a missing table must be Ok(Err(text)), got {other:?}"),
    }
}

#[test]
fn cli_profiles_answers_the_snapshot_shape() {
    let table =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles/cli-profiles.json");
    let body = view(&table)
        .get(false)
        .expect("no OS error")
        .expect("a snapshot");
    let j: serde_json::Value = serde_json::from_str(&body).expect("JSON");
    for key in ["tools", "checked_at", "ttl", "owners", "projects"] {
        assert!(j.get(key).is_some(), "{key} missing: {body}");
    }
    assert_eq!(j["ttl"], 60);
}
