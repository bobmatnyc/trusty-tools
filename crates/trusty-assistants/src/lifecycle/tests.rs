//! Stop state and agenda, offline (#12453, item 2).
//!
//! Why: a stop that changes state on a wrong, expired or superseded nonce, or
//! a marker that reads as "running" when it cannot be read, would let a
//! stopped instance act. Each refusal compares the whole home tree byte for
//! byte before and after.
//! Test: this module IS the test surface.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};

use super::agenda::{self, AgendaError, DoneOutcome};
use super::*;
use crate::assistants::{AssistantHome, AssistantInstanceId};

/// A home `izzie` with instructions, under a temp root.
fn home() -> (tempfile::TempDir, AssistantHome) {
    home_named("izzie")
}

fn home_named(id: &str) -> (tempfile::TempDir, AssistantHome) {
    let root = tempfile::tempdir().expect("tempdir");
    let home = AssistantHome::under(root.path(), AssistantInstanceId::new(id).expect("id"));
    std::fs::create_dir_all(home.path()).expect("home");
    std::fs::write(home.instructions_path(), "You are Izzie.\n").expect("instructions");
    (root, home)
}

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap()
}

/// Every path under `root` with its bytes (`None` for a directory).
fn tree(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read_dir") {
            let path = entry.expect("entry").path();
            let rel = path.strip_prefix(root).expect("under root").to_path_buf();
            if path.is_dir() {
                out.insert(rel, None);
                stack.push(path);
            } else {
                out.insert(rel, Some(std::fs::read(&path).expect("read")));
            }
        }
    }
    out
}

fn issue(home: &AssistantHome, now: DateTime<Utc>) -> StopRequest {
    match request_stop(home, now).expect("request") {
        StopRequestOutcome::Issued(request) => request,
        other => panic!("expected a new request, got {other:?}"),
    }
}

#[test]
fn a_confirmed_nonce_stops_the_instance() {
    let (_root, home) = home();
    assert_eq!(stop_state(&home), StopState::Running);
    assert!(refusal(&home).is_none());
    let request = issue(&home, t0());
    assert_eq!(
        confirm_stop(&home, &request.nonce, t0() + Duration::seconds(30)).expect("confirm"),
        ConfirmOutcome::Stopped
    );
    let marker: StoppedMarker =
        serde_json::from_slice(&std::fs::read(marker_path(&home)).unwrap()).unwrap();
    assert_eq!(marker.by, "cli");
    assert_eq!(marker.v, LIFECYCLE_VERSION);
    assert!(!request_path(&home).exists(), "the request is removed");
    let reason = refusal(&home).expect("stopped");
    assert!(reason.contains("assistant `izzie` is stopped"), "{reason}");
    assert!(reason.contains(STOPPED_FILE), "names the escape: {reason}");
}

#[test]
fn wrong_nonce_changes_nothing() {
    let (root, home) = home();
    issue(&home, t0());
    let before = tree(root.path());
    let err = confirm_stop(&home, "not-the-nonce", t0()).unwrap_err();
    assert!(matches!(err, LifecycleError::WrongNonce { .. }), "{err}");
    assert_eq!(tree(root.path()), before, "the home tree is byte-identical");
    assert_eq!(stop_state(&home), StopState::Running);
}

#[test]
fn expired_nonce_changes_nothing() {
    let (root, home) = home();
    let request = issue(&home, t0());
    let before = tree(root.path());
    let late = t0() + Duration::seconds(STOP_NONCE_TTL_SECS + 1);
    let err = confirm_stop(&home, &request.nonce, late).unwrap_err();
    assert!(matches!(err, LifecycleError::Expired { .. }), "{err}");
    assert_eq!(tree(root.path()), before, "the home tree is byte-identical");
    assert_eq!(stop_state(&home), StopState::Running);
}

#[test]
fn second_request_invalidates_first() {
    let (root, home) = home();
    let first = issue(&home, t0());
    let second = issue(&home, t0() + Duration::seconds(5));
    assert_ne!(first.nonce, second.nonce);
    let before = tree(root.path());
    let err = confirm_stop(&home, &first.nonce, t0() + Duration::seconds(10)).unwrap_err();
    assert!(matches!(err, LifecycleError::WrongNonce { .. }), "{err}");
    assert_eq!(tree(root.path()), before, "the home tree is byte-identical");
    assert_eq!(
        confirm_stop(&home, &second.nonce, t0() + Duration::seconds(10)).unwrap(),
        ConfirmOutcome::Stopped
    );
}

#[test]
fn a_confirm_with_no_request_changes_nothing() {
    let (root, home) = home();
    let before = tree(root.path());
    let err = confirm_stop(&home, "anything", t0()).unwrap_err();
    assert!(matches!(err, LifecycleError::NoRequest { .. }), "{err}");
    assert_eq!(tree(root.path()), before, "not even a lock file appears");
}

#[test]
fn a_request_on_a_stopped_instance_changes_nothing() {
    let (root, home) = home();
    let request = issue(&home, t0());
    confirm_stop(&home, &request.nonce, t0()).unwrap();
    let before = tree(root.path());
    assert!(matches!(
        request_stop(&home, t0()).unwrap(),
        StopRequestOutcome::AlreadyStopped { .. }
    ));
    assert!(matches!(
        confirm_stop(&home, &request.nonce, t0()).unwrap(),
        ConfirmOutcome::AlreadyStopped { .. }
    ));
    assert_eq!(tree(root.path()), before);
}

#[test]
fn stale_tmp_without_marker_is_not_stopped() {
    let (_root, home) = home();
    let mut tmp = marker_path(&home).into_os_string();
    tmp.push(".tmp");
    std::fs::write(PathBuf::from(tmp), b"{\"v\":1").unwrap();
    assert_eq!(stop_state(&home), StopState::Running);
}

#[test]
fn unparseable_marker_is_stopped() {
    let (_root, home) = home();
    std::fs::write(marker_path(&home), b"not json").unwrap();
    let state = stop_state(&home);
    let reason = state.reason().expect("an unparseable marker is stopped");
    assert!(reason.contains("unreadable"), "{reason}");
    // An empty marker is stopped too.
    std::fs::write(marker_path(&home), b"").unwrap();
    assert!(stop_state(&home).reason().is_some());
}

/// Why: #13116 — only a parsed marker is a recorded stop.
/// Test: itself.
#[test]
fn a_recorded_stop_is_recorded_and_a_corrupt_marker_is_not() {
    let (_root, home) = home();
    assert!(!stop_is_recorded(&home), "no marker");
    std::fs::write(marker_path(&home), b"not json").unwrap();
    assert!(!stop_is_recorded(&home), "corrupt marker");
    std::fs::write(marker_path(&home), b"").unwrap();
    assert!(!stop_is_recorded(&home), "empty marker");
    let marker = StoppedMarker {
        v: 1,
        stopped_at: "2026-01-01T00:00:00Z".into(),
        by: "cli".into(),
        ta_version: "0.0.0".into(),
    };
    std::fs::write(marker_path(&home), serde_json::to_vec(&marker).unwrap()).unwrap();
    assert!(stop_is_recorded(&home), "parsed marker");
}

#[test]
fn an_unstatable_marker_is_stopped() {
    use std::os::unix::fs::PermissionsExt;
    let (_root, home) = home();
    let mode = |m| std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(m));
    mode(0o000).unwrap();
    let probe = std::fs::symlink_metadata(marker_path(&home));
    let state = stop_state(&home);
    mode(0o755).unwrap();
    // Root can stat through 0000; the case only holds where the stat fails.
    if probe.is_err() {
        assert!(
            state.reason().is_some(),
            "a failed stat is stopped: {state:?}"
        );
    }
}

/// #12453: with the home at write+search only, the marker rename succeeds and
/// the directory open for the sync fails; the confirm must still report
/// `Stopped`, or the CLI skips the daemon signal for a stopped instance.
#[test]
fn a_failed_directory_sync_still_stops() {
    use std::os::unix::fs::PermissionsExt;
    let (_root, home) = home();
    let request = issue(&home, t0());
    let mode = |m| std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(m));
    mode(0o300).unwrap();
    let sync_fails = std::fs::File::open(home.path()).is_err();
    let outcome = confirm_stop(&home, &request.nonce, t0());
    mode(0o755).unwrap();
    // Root can open through 0300; the case only holds where the open fails.
    if sync_fails {
        assert_eq!(
            outcome.expect("a stop whose marker landed"),
            ConfirmOutcome::Stopped
        );
        assert!(marker_path(&home).exists());
        assert!(stop_state(&home).reason().is_some());
    }
}

#[test]
fn one_instances_nonce_cannot_stop_another() {
    let (_ra, a) = home_named("alpha");
    let (rb, b) = home_named("beta");
    let request = issue(&a, t0());
    issue(&b, t0());
    let before = tree(rb.path());
    assert!(confirm_stop(&b, &request.nonce, t0()).is_err());
    assert_eq!(tree(rb.path()), before);
    assert_eq!(stop_state(&b), StopState::Running);
    assert_eq!(stop_state(&a), StopState::Running);
}

// ─── agenda ──────────────────────────────────────────────────────────────────

#[test]
fn newer_agenda_unknown_fields_round_trip() {
    let (_root, home) = home();
    std::fs::create_dir_all(home.stores_dir()).unwrap();
    let written = serde_json::json!({
        "v": 1,
        "future_top": {"kept": true},
        "goals": [{
            "id": "g1", "text": "old goal", "created_at": "2026-11-01T00:00:00Z",
            "priority": "high"
        }],
        "commitments": [{
            "id": "c1", "text": "old commitment", "created_at": "2026-11-01T00:00:00Z",
            "owner": "alex"
        }]
    });
    std::fs::write(agenda::agenda_path(&home), written.to_string()).unwrap();
    agenda::add_goal(&home, "new goal", t0()).unwrap();
    let raw: serde_json::Value =
        serde_json::from_slice(&std::fs::read(agenda::agenda_path(&home)).unwrap()).unwrap();
    assert_eq!(raw["future_top"], serde_json::json!({"kept": true}));
    assert_eq!(raw["goals"][0]["priority"], "high");
    assert_eq!(raw["commitments"][0]["owner"], "alex");
    assert_eq!(raw["goals"][1]["text"], "new goal");
    assert_eq!(raw["v"], 1);
}

#[test]
fn v2_agenda_refuses_write_but_renders() {
    let (_root, home) = home();
    std::fs::create_dir_all(home.stores_dir()).unwrap();
    let written = serde_json::json!({
        "v": 2,
        "goals": [{"id": "g1", "text": "a v2 goal", "created_at": "2026-11-01T00:00:00Z"}],
        "new_section": []
    })
    .to_string();
    std::fs::write(agenda::agenda_path(&home), &written).unwrap();
    let loaded = agenda::load(&home).expect("a newer agenda is readable");
    assert!(loaded.render_list().contains("a v2 goal"));
    assert_eq!(loaded.open_goals().count(), 1);
    let err = agenda::add_goal(&home, "refused", t0()).unwrap_err();
    assert!(matches!(err, AgendaError::Newer { found: 2, .. }), "{err}");
    assert!(err.to_string().contains("newer ta"), "{err}");
    assert!(matches!(
        agenda::mark_done(&home, 1, t0()).unwrap_err(),
        AgendaError::Newer { .. }
    ));
    assert_eq!(
        std::fs::read_to_string(agenda::agenda_path(&home)).unwrap(),
        written,
        "the file is byte-identical"
    );
}

#[test]
fn done_marks_the_numbered_item() {
    let (_root, home) = home();
    agenda::add_goal(&home, "goal one", t0()).unwrap();
    let due = NaiveDate::from_ymd_opt(2026, 12, 24);
    agenda::add_commitment(&home, "send the report", due, t0()).unwrap();
    let list = agenda::load(&home).unwrap().render_list();
    assert!(list.contains("1. goal: goal one"), "{list}");
    assert!(
        list.contains("2. commitment: send the report (due 2026-12-24)"),
        "{list}"
    );
    assert_eq!(
        agenda::mark_done(&home, 2, t0()).unwrap(),
        DoneOutcome::Done
    );
    assert_eq!(
        agenda::mark_done(&home, 2, t0()).unwrap(),
        DoneOutcome::AlreadyDone
    );
    assert!(matches!(
        agenda::mark_done(&home, 3, t0()).unwrap_err(),
        AgendaError::NoSuchItem(3)
    ));
    let loaded = agenda::load(&home).unwrap();
    assert_eq!(loaded.open_goals().count(), 1);
    assert_eq!(loaded.open_commitments().count(), 0);
    assert!(matches!(
        agenda::add_goal(&home, "  ", t0()),
        Err(AgendaError::BadText)
    ));
}

#[test]
fn an_unparseable_agenda_is_an_error_and_untouched() {
    let (_root, home) = home();
    std::fs::create_dir_all(home.stores_dir()).unwrap();
    std::fs::write(agenda::agenda_path(&home), b"{oops").unwrap();
    assert!(matches!(
        agenda::load(&home),
        Err(AgendaError::Corrupt { .. })
    ));
    assert!(agenda::add_goal(&home, "x", t0()).is_err());
    assert_eq!(std::fs::read(agenda::agenda_path(&home)).unwrap(), b"{oops");
}
