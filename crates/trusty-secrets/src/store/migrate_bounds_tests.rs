//! Tests for the migrate bounds' stop text and session probe (#12590).
//!
//! Test: itself.

use std::time::Duration;

use super::*;

fn timed_out(operation: &'static str, waited: Duration) -> SecretsError {
    SecretsError::Timeout {
        backend: BackendId::KEYCHAIN.to_string(),
        operation,
        vault: "trusty/acme".to_owned(),
        key: "KEY_ONE".to_owned(),
        waited,
    }
}

/// Why: #12590 AC1 + AC3 — the audit record and reply must name the step a
/// migrate waited on and why: an unanswered prompt (and whether one could
/// be shown), a held write lock, or a session that can show no prompt. A
/// stop before any write says nothing changed; other errors are not stops.
/// No text may carry a key name.
/// Test: itself.
#[test]
fn stop_reason_names_the_step_and_the_cause() {
    let legacy = Step::Legacy { n: 7, of: 204 };
    let wait = Duration::from_secs(20);
    let cases: [(Step, SecretsError, Option<bool>, &[&str]); 6] = [
        (
            legacy,
            timed_out("read", wait),
            Some(true),
            &[
                "stopped while reading legacy item 7 of 204",
                "the Keychain prompt was not answered within 20.0 s",
                "GUI access",
                "nothing was changed",
            ],
        ),
        (
            legacy,
            timed_out("read", wait),
            Some(false),
            &[
                "the Keychain prompt was not answered",
                "none could be shown",
            ],
        ),
        (
            legacy,
            timed_out("read", wait),
            None,
            &["whether a prompt could be shown is unknown"],
        ),
        (
            Step::WriteLock,
            timed_out(LOCK_OPERATION, wait),
            Some(true),
            &[
                "stopped while waiting for the store write lock",
                "still held",
            ],
        ),
        (
            Step::Probe,
            SecretsError::KeychainNoSession {
                vault: "trusty-secrets.vault-blob".to_owned(),
                key: "v1".to_owned(),
                status: -25308,
            },
            Some(false),
            &[
                "reading the vault blob item",
                "no Keychain prompt could be shown",
                "-25308",
            ],
        ),
        (
            Step::WritingBlob,
            timed_out("write", Duration::ZERO),
            Some(true),
            &["stopped while writing the vault blob", "no time was left"],
        ),
    ];
    for (step, err, gui, wants) in cases {
        let text = stop_reason(step, &err, gui).expect("a bounded stop");
        for want in wants {
            assert!(text.contains(want), "{text:?} lacks {want:?}");
        }
        assert!(!text.contains("KEY_ONE"), "a key name in {text:?}");
    }
    let after_writes = stop_reason(Step::WritingBlob, &timed_out("write", Duration::ZERO), None);
    assert!(!after_writes.unwrap().contains("nothing was changed"));
    let other = crate::store::vault_blob::item_error(&ItemId::blob(), "broken");
    assert_eq!(stop_reason(legacy, &other, Some(true)), None);
    assert!(late_reason(Step::Repin).starts_with("stopped while re-pinning the vault blob"));
}

/// Why: #12590 AC3 — whether a prompt can be shown is read from the
/// server's security session; on macOS that read must answer, never be
/// unknown. Off macOS it is unknown.
/// Test: itself.
#[test]
fn gui_session_answers_on_macos() {
    assert_eq!(gui_session().is_some(), cfg!(target_os = "macos"));
}
