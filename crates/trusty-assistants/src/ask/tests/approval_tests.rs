//! Tests for `crate::ask::approval` (#12453): the owner-approval gate.

use std::io::Write;

use serde_json::{Value, json};

use super::*;

const MAIL: &str = "send_mail";

fn ctx(dir: &tempfile::TempDir) -> ApprovalCtx {
    ApprovalCtx {
        home: dir.path().join("ada"),
        instance: "ada".into(),
        thread_id: "t1".into(),
        account: "ada@example.com".into(),
    }
}

fn mail() -> Value {
    json!({"to": "bob@example.com", "subject": "Lunch", "body": "Noon?\nAda"})
}

fn approve(ctx: &ApprovalCtx, id: &str) {
    let text = owner_step(&ctx.home, &ctx.instance, id, true)
        .expect("approve")
        .expect("a write action");
    assert!(text.contains("Nothing was executed"), "{text}");
}

#[test]
fn an_approved_action_is_permitted_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = ctx(&dir);
    let pending = propose(&ctx, "send_mail", &mail()).expect("propose");
    assert!(pending.id.starts_with("wa-"));
    assert_eq!(pending.payload_hash, payload_hash(&mail()));
    for line in ["to: bob@example.com", "subject: Lunch", "body:\nNoon?\nAda"] {
        assert!(pending.display.contains(line), "{}", pending.display);
    }
    approve(&ctx, &pending.id);
    let ok = permission(&ctx, MAIL, &pending.id, &mail()).expect("permitted");
    assert_eq!(
        (ok.kind.as_str(), ok.account.as_str()),
        ("send_mail", "ada@example.com")
    );
    assert_eq!(
        permission(&ctx, MAIL, &pending.id, &mail()),
        Err(Refused::Consumed {
            id: pending.id.clone()
        })
    );
    assert!(matches!(
        owner_step(&ctx.home, &ctx.instance, &pending.id, true),
        Err(ApprovalError::NotOpen { state: "used", .. })
    ));
}

#[test]
fn an_unapproved_action_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = ctx(&dir);
    let pending = propose(&ctx, "send_mail", &mail()).expect("propose");
    assert_eq!(
        permission(&ctx, MAIL, &pending.id, &mail()),
        Err(Refused::NotApproved {
            id: pending.id.clone()
        })
    );
    assert_eq!(
        permission(&ctx, MAIL, "wa-0000000000", &mail()),
        Err(Refused::Missing {
            id: "wa-0000000000".into()
        })
    );
}

#[test]
fn an_approval_in_another_thread_or_instance_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = ctx(&dir);
    let pending = propose(&ctx, "send_mail", &mail()).expect("propose");
    approve(&ctx, &pending.id);
    let other_thread = ApprovalCtx {
        thread_id: "t2".into(),
        ..ctx.clone()
    };
    assert_eq!(
        permission(&other_thread, MAIL, &pending.id, &mail()),
        Err(Refused::ThreadMismatch {
            id: pending.id.clone()
        })
    );
    let other_instance = ApprovalCtx {
        instance: "bea".into(),
        ..ctx.clone()
    };
    assert_eq!(
        permission(&other_instance, MAIL, &pending.id, &mail()),
        Err(Refused::InstanceMismatch {
            id: pending.id.clone()
        })
    );
    // Refusals consume nothing: the right thread still gets its one use.
    assert!(permission(&ctx, MAIL, &pending.id, &mail()).is_ok());
}

#[test]
fn a_changed_payload_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = ctx(&dir);
    let pending = propose(&ctx, "send_mail", &mail()).expect("propose");
    approve(&ctx, &pending.id);
    let changed = json!({"to": "eve@example.com", "subject": "Lunch", "body": "Noon?\nAda"});
    assert_eq!(
        permission(&ctx, MAIL, &pending.id, &changed),
        Err(Refused::PayloadMismatch {
            id: pending.id.clone()
        })
    );
}

#[test]
fn an_account_mismatch_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = ctx(&dir);
    let pending = propose(&ctx, "send_mail", &mail()).expect("propose");
    approve(&ctx, &pending.id);
    let other_account = ApprovalCtx {
        account: "owner@example.com".into(),
        ..ctx.clone()
    };
    assert_eq!(
        permission(&other_account, MAIL, &pending.id, &mail()),
        Err(Refused::AccountMismatch {
            id: pending.id.clone()
        })
    );
}

#[test]
fn a_newer_proposal_voids_the_older_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = ctx(&dir);
    let old = propose(&ctx, "send_mail", &mail()).expect("propose");
    approve(&ctx, &old.id);
    let newer = json!({"to": "bob@example.com", "subject": "Lunch", "body": "1pm?"});
    let new = propose(&ctx, "send_mail", &newer).expect("propose");
    assert_ne!(old.id, new.id);
    assert_eq!(
        permission(&ctx, MAIL, &old.id, &mail()),
        Err(Refused::Voided { id: old.id.clone() })
    );
    assert!(matches!(
        owner_step(&ctx.home, &ctx.instance, &old.id, true),
        Err(ApprovalError::NotOpen {
            state: "voided",
            ..
        })
    ));
    assert_eq!(
        permission(&ctx, MAIL, &new.id, &newer),
        Err(Refused::NotApproved { id: new.id.clone() })
    );
}

#[test]
fn the_same_proposal_keeps_its_id_and_approval() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = ctx(&dir);
    let first = propose(&ctx, "send_mail", &mail()).expect("propose");
    approve(&ctx, &first.id);
    let again = propose(&ctx, "send_mail", &mail()).expect("propose");
    assert_eq!(first, again);
    assert!(permission(&ctx, MAIL, &first.id, &mail()).is_ok());
}

#[test]
fn a_corrupt_store_line_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = ctx(&dir);
    let pending = propose(&ctx, "send_mail", &mail()).expect("propose");
    approve(&ctx, &pending.id);
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(store_path(&ctx.home))
        .expect("open store");
    file.write_all(b"{not json\n").expect("corrupt");
    drop(file);
    assert!(matches!(
        permission(&ctx, MAIL, &pending.id, &mail()),
        Err(Refused::Store { .. })
    ));
    assert!(matches!(
        propose(&ctx, "send_mail", &mail()),
        Err(ApprovalError::Store { .. })
    ));
}

#[test]
fn approve_without_yes_records_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = ctx(&dir);
    let pending = propose(&ctx, "send_mail", &mail()).expect("propose");
    let before = std::fs::read(store_path(&ctx.home)).expect("read");
    let text = owner_step(&ctx.home, &ctx.instance, &pending.id, false)
        .expect("review")
        .expect("a write action");
    assert!(text.contains(&pending.display), "{text}");
    assert!(text.contains("status: pending"), "{text}");
    assert!(text.contains("--yes"), "{text}");
    assert_eq!(std::fs::read(store_path(&ctx.home)).expect("read"), before);
    assert_eq!(
        permission(&ctx, MAIL, &pending.id, &mail()),
        Err(Refused::NotApproved {
            id: pending.id.clone()
        })
    );
}

#[test]
fn an_unknown_id_falls_through_to_handoff_keys() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = ctx(&dir);
    assert!(
        owner_step(&ctx.home, "ada", "k1", true)
            .expect("no store")
            .is_none()
    );
    assert!(!store_path(&ctx.home).exists(), "a lookup creates no store");
    propose(&ctx, "send_mail", &mail()).expect("propose");
    assert!(
        owner_step(&ctx.home, "ada", "k1", true)
            .expect("lookup")
            .is_none()
    );
}

#[test]
fn the_payload_hash_ignores_key_order() {
    let a: Value = serde_json::from_str(r#"{"b":[1,{"y":2,"x":"s"}],"a":null}"#).expect("json");
    let b = json!({"a": null, "b": [1, {"x": "s", "y": 2}]});
    assert_eq!(payload_hash(&a), payload_hash(&b));
    assert_ne!(payload_hash(&a), payload_hash(&json!({"a": null})));
}

#[test]
fn a_blank_context_field_is_never_proposed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let blank = ApprovalCtx {
        account: " ".into(),
        ..ctx(&dir)
    };
    assert!(matches!(
        propose(&blank, "send_mail", &mail()),
        Err(ApprovalError::Empty { field: "account" })
    ));
}

#[test]
fn an_approval_for_another_kind_is_refused_and_not_consumed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = ctx(&dir);
    let pending = propose(&ctx, MAIL, &mail()).expect("propose");
    approve(&ctx, &pending.id);
    assert_eq!(
        permission(&ctx, "edit_doc", &pending.id, &mail()),
        Err(Refused::KindMismatch {
            id: pending.id.clone()
        })
    );
    assert!(permission(&ctx, MAIL, &pending.id, &mail()).is_ok());
    assert_eq!(
        permission(&ctx, MAIL, &pending.id, &mail()),
        Err(Refused::Consumed {
            id: pending.id.clone()
        })
    );
}

#[test]
fn concurrent_permission_calls_grant_exactly_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = ctx(&dir);
    let pending = propose(&ctx, MAIL, &mail()).expect("propose");
    approve(&ctx, &pending.id);
    let barrier = std::sync::Barrier::new(8);
    let results: Vec<Result<Approved, Refused>> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..8)
            .map(|_| {
                s.spawn(|| {
                    barrier.wait();
                    permission(&ctx, MAIL, &pending.id, &mail())
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("thread"))
            .collect()
    });
    assert_eq!(
        results.iter().filter(|r| r.is_ok()).count(),
        1,
        "{results:?}"
    );
    let consumed = Refused::Consumed {
        id: pending.id.clone(),
    };
    assert!(
        results
            .iter()
            .all(|r| r.is_ok() || r.as_ref().err() == Some(&consumed)),
        "{results:?}"
    );
}

#[test]
fn an_unreadable_store_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = ctx(&dir);
    std::fs::create_dir_all(store_path(&ctx.home)).expect("a directory at the store path");
    assert!(matches!(
        permission(&ctx, MAIL, "wa-0000000000", &mail()),
        Err(Refused::Store { .. })
    ));
    assert!(matches!(
        propose(&ctx, MAIL, &mail()),
        Err(ApprovalError::Store { .. })
    ));
}

#[cfg(unix)]
#[test]
fn the_store_file_is_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = ctx(&dir);
    propose(&ctx, MAIL, &mail()).expect("propose");
    let mode = std::fs::metadata(store_path(&ctx.home))
        .expect("store")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}
