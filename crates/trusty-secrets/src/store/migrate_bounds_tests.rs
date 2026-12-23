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
                "a Keychain read did not answer within 20.0 s",
                "this server's session can show a prompt, so one may be waiting",
                "nothing was changed",
            ],
        ),
        (
            legacy,
            timed_out("read", wait),
            Some(false),
            &[
                "a Keychain read did not answer",
                "this server's session cannot show a Keychain prompt",
            ],
        ),
        (
            legacy,
            timed_out("read", wait),
            None,
            &["whether this server's session can show a prompt is unknown"],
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
    // #12590: a stop inside finish or rollback says how far it got.
    let finishing = Step::Finishing { done: 3, of: 13 };
    let late = late_reason(finishing);
    assert!(
        late.contains("deleting the old per-item items, 3 of 13 done"),
        "{late}"
    );
    assert!(late.contains("no further write or delete starts"), "{late}");
    let rolling = stop_reason(
        Step::RollingBack { done: 2, of: 5 },
        &timed_out("write", Duration::ZERO),
        None,
    );
    assert!(
        rolling.is_some_and(|t| t.contains("writing the per-item items back, 2 of 5 done")),
        "a rollback stop lost its count"
    );
}

/// Why: #12590 AC3 — whether a prompt can be shown is read from the
/// server's security session; on macOS that read must answer, never be
/// unknown. Off macOS it is unknown.
/// Test: itself.
#[test]
fn gui_session_answers_on_macos() {
    assert_eq!(gui_session().is_some(), cfg!(target_os = "macos"));
}
