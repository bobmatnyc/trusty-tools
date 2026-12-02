//! `ta stop`'s daemon signal, with the signaller injected (#12453).
//!
//! Why: a failed SIGTERM must exit non-zero, and a rerun of `ta stop` on a
//! stopped instance must signal again, or an older daemon keeps serving.
//! Test: this module IS the test surface.

use std::cell::Cell;

use chrono::{TimeZone, Utc};

use super::*;
use crate::assistants::AssistantInstanceId;
use crate::lifecycle::stop_state;

fn home() -> (tempfile::TempDir, AssistantHome) {
    let root = tempfile::tempdir().expect("tempdir");
    let id = AssistantInstanceId::new("izzie").expect("id");
    let home = AssistantHome::under(root.path(), id);
    std::fs::create_dir_all(home.path()).expect("home");
    (root, home)
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap()
}

fn signal_failed() -> AskDaemonError {
    AskDaemonError::Io {
        what: "signal the running ask daemon",
        source: std::io::Error::from_raw_os_error(libc::EPERM),
    }
}

/// Issue and confirm a stop, signalling nobody.
async fn stopped(home: &AssistantHome) {
    let StopRequestOutcome::Issued(request) = request_stop(home, now()).expect("request") else {
        panic!("expected a new request");
    };
    stop_instance(home, Some(&request.nonce), now(), |_| async { Ok(None) })
        .await
        .expect("stop");
}

#[tokio::test]
async fn a_failed_signal_is_an_error_and_the_stop_stands() {
    let (_root, home) = home();
    let StopRequestOutcome::Issued(request) = request_stop(&home, now()).expect("request") else {
        panic!("expected a new request");
    };
    let err = stop_instance(&home, Some(&request.nonce), now(), |_| async {
        Err(signal_failed())
    })
    .await
    .expect_err("a failed signal is an error");
    let msg = format!("{err:#}");
    assert!(msg.contains("was not signalled"), "{msg}");
    assert!(msg.contains("again to retry"), "{msg}");
    assert!(stop_state(&home).reason().is_some(), "the stop stands");
}

#[tokio::test]
async fn an_already_stopped_instance_is_signalled_again() {
    let (_root, home) = home();
    stopped(&home).await;
    for nonce in [None, Some("any-nonce")] {
        let calls = Cell::new(0);
        stop_instance(&home, nonce, now(), |_| {
            calls.set(calls.get() + 1);
            async { Ok(Some(42)) }
        })
        .await
        .expect("a delivered signal succeeds");
        assert_eq!(calls.get(), 1, "{nonce:?} signals again");
        let err = stop_instance(&home, nonce, now(), |_| async { Err(signal_failed()) })
            .await
            .expect_err("a failed retry is an error");
        assert!(
            format!("{err:#}").contains("was not signalled"),
            "{nonce:?}"
        );
    }
}
