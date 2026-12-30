//! Tests for pending presence requests (#8878 PR2b-1a).

use std::path::Path;

use super::*;
use crate::core::presence_test_support::{
    ARCHITECT, NOW, TTL, key, request, request_for, root, snapshot,
};
use crate::core::twin_identity::ClaudeProcess;

#[test]
fn a_request_round_trips_sealed_8878() {
    let (_d, root) = root();
    let made = request(&root, "write .claude/settings.json");
    assert_eq!(made.id.len(), 32);
    assert_eq!(made.expires, NOW + TTL.as_secs());
    assert_eq!(load(&root, &key(), &made.id, NOW + 1), Ok(made.clone()));
    assert_eq!(
        load(&root, &key(), "../../x", NOW),
        Err(RequestError::InvalidId)
    );
    // A request edited to name another PID no longer verifies.
    let path = pending_path(&root, &made.id).expect("path");
    let edited = Pending {
        pid: 1,
        ..made.clone()
    };
    std::fs::remove_file(&path).expect("rm");
    crate::core::architect_session::write_owner_only(
        &path,
        &serde_json::to_vec(&edited).expect("json"),
    )
    .expect("write");
    let before = snapshot(&root);
    assert_eq!(
        load(&root, &key(), &made.id, NOW),
        Err(RequestError::Forged)
    );
    assert_eq!(snapshot(&root), before, "a refused load consumes nothing");
}

/// Architect Q6: the caller's action text is always labelled.
#[test]
fn the_action_text_is_labelled_unverified_origin_8878() {
    let (_d, root) = root();
    let made = request(&root, "write .claude/settings.json");
    assert_eq!(
        made.action_label(),
        "write .claude/settings.json (unverified origin)"
    );
    assert_eq!(made.action_hash, action_hash("write .claude/settings.json"));
}

/// Architect Q8: one request per PID per two minutes.
#[test]
fn one_request_per_pid_per_two_minutes_8878() {
    let (_d, root) = root();
    request(&root, "a");
    let again = create(&root, &key(), new_for(ARCHITECT), TTL, NOW + 119);
    assert_eq!(again, Err(RequestError::RateLimited));
    request_for(&root, ARCHITECT, "b", NOW + 120);
}

/// Architect Q8: at most 16 live requests; expired ones are cleared.
#[test]
fn the_pending_cap_is_16_8878() {
    let (_d, root) = root();
    for pid in 0..PENDING_CAP as u32 {
        request_for(
            &root,
            ClaudeProcess {
                pid: 10 + pid,
                start_time: 1,
            },
            "a",
            NOW,
        );
    }
    let full = create(
        &root,
        &key(),
        new_for(ClaudeProcess {
            pid: 99,
            start_time: 1,
        }),
        TTL,
        NOW,
    );
    assert_eq!(full, Err(RequestError::Full));
    // Once they expire they are cleared, and a new request fits.
    let later = NOW + TTL.as_secs();
    request_for(
        &root,
        ClaudeProcess {
            pid: 99,
            start_time: 1,
        },
        "a",
        later,
    );
    assert_eq!(
        std::fs::read_dir(pending_dir(&root)).expect("dir").count(),
        1
    );
}

#[test]
fn an_expired_request_is_refused_8878() {
    let (_d, root) = root();
    let made = request(&root, "a");
    assert_eq!(
        load(&root, &key(), &made.id, made.expires),
        Err(RequestError::Expired)
    );
    let long = create(&root, &key(), new_for(ARCHITECT), MAX_TTL + TTL, NOW + 500);
    assert!(matches!(long, Err(RequestError::OutOfBounds(_))));
}

fn new_for(claude: ClaudeProcess) -> NewRequest {
    NewRequest {
        pid: claude.pid,
        start_time: claude.start_time,
        project: "p".to_owned(),
        session: "s".to_owned(),
        action: "a".to_owned(),
    }
}

/// #8878: at the 1-minute TTL floor, an expired request still holds its PID's
/// 2-minute window (Architect Q8).
#[test]
fn the_rate_window_holds_at_the_ttl_floor_8878() {
    let (_d, root) = root();
    let floor = crate::core::presence_config::PresenceConfig {
        request_ttl_minutes: 0,
        ..Default::default()
    }
    .request_ttl();
    create(&root, &key(), new_for(ARCHITECT), floor, NOW).expect("first");
    let expired_but_in_window = NOW + floor.as_secs() + 1;
    assert_eq!(
        create(
            &root,
            &key(),
            new_for(ARCHITECT),
            floor,
            expired_but_in_window
        ),
        Err(RequestError::RateLimited)
    );
    create(
        &root,
        &key(),
        new_for(ARCHITECT),
        floor,
        NOW + RATE_WINDOW.as_secs(),
    )
    .expect("after the window");
}

/// #13963: the fixed `claude` request every seal test below starts from.
fn golden_claude() -> Pending {
    let action = "write config.toml".to_owned();
    Pending {
        id: "0123456789abcdef0123456789abcdef".to_owned(),
        pid: ARCHITECT.pid,
        start_time: ARCHITECT.start_time,
        project: "trusty-tools".to_owned(),
        session: "tm-architect".to_owned(),
        action_hash: action_hash(&action),
        action,
        created: NOW,
        expires: NOW + TTL.as_secs(),
        mac: String::new(),
        computer: None,
    }
}

/// Write `pending` as its request file, replacing any file there.
fn store(root: &Path, pending: &Pending) {
    let path = pending_path(root, &pending.id).expect("path");
    let _ = std::fs::remove_file(&path);
    std::fs::create_dir_all(pending_dir(root)).expect("mkdir");
    crate::core::architect_session::write_owner_only(
        &path,
        &serde_json::to_vec(pending).expect("json"),
    )
    .expect("write");
}

/// #13963: a `claude` request's seal bytes and MAC are pinned to the
/// pre-#13963 format (computed outside Rust), so requests already on disk
/// still verify, and its JSON carries no `computer` key.
#[test]
fn the_claude_seal_is_unchanged_by_the_computer_kind_13963() {
    let mut golden = golden_claude();
    assert_eq!(
        golden.action_hash,
        "2d0830f5eb2f1ee3f7b26e3b0ef5fdf45613db942bea3b0eac8fa155888bbcec"
    );
    let mut expected = b"tm-presence-request-v1\0".to_vec();
    for field in [
        golden.id.as_str(),
        "4242",
        "1799990000",
        "trusty-tools",
        "tm-architect",
        "write config.toml",
        &golden.action_hash,
        "1800000000",
        "1800000300",
    ] {
        expected.extend_from_slice(format!("{}:{field}", field.len()).as_bytes());
    }
    assert_eq!(golden.message(), expected);
    golden.mac = key().seal(&golden.message());
    assert_eq!(
        golden.mac,
        "598c45019d7e240e1b399dc4fb36b84fdbcc1efd24cb9e209468d86f9327d81b"
    );
    let json = serde_json::to_value(&golden).expect("json");
    assert!(json.get("computer").is_none(), "{json}");
}

fn computer_grant() -> ComputerGrant {
    ComputerGrant {
        app_name: "Google Chrome".to_owned(),
        bundle_id: "com.google.Chrome".to_owned(),
        tools: vec!["click".to_owned()],
        ttl_secs: 600,
        broker_nonce: "0123456789abcdef0123456789abcdef".to_owned(),
    }
}

/// #13963: the kind is sealed both ways: removing `computer` from a sealed
/// computer request, or adding it to a sealed `claude` request, is forged.
#[test]
fn adding_or_removing_the_computer_fields_breaks_the_seal_13963() {
    let (_d, root) = root();
    let made = create_computer(
        &root,
        &key(),
        (ARCHITECT.pid, ARCHITECT.start_time),
        computer_grant(),
        TTL,
        NOW,
    )
    .expect("create");
    store(
        &root,
        &Pending {
            computer: None,
            ..made.clone()
        },
    );
    assert_eq!(
        load(&root, &key(), &made.id, NOW),
        Err(RequestError::Forged)
    );
    let mut claude = golden_claude();
    claude.mac = key().seal(&claude.message());
    store(&root, &claude);
    assert!(load(&root, &key(), &claude.id, NOW).is_ok());
    store(
        &root,
        &Pending {
            computer: Some(computer_grant()),
            ..claude.clone()
        },
    );
    assert_eq!(
        load(&root, &key(), &claude.id, NOW),
        Err(RequestError::Forged)
    );
}

/// #13963: a computer record whose action is not the rendering of its
/// fields is refused, even when the seal and the action hash match.
#[test]
fn a_computer_record_with_another_action_text_is_refused_13963() {
    let (_d, root) = root();
    let made = create_computer(
        &root,
        &key(),
        (ARCHITECT.pid, ARCHITECT.start_time),
        computer_grant(),
        TTL,
        NOW,
    )
    .expect("create");
    let action = made
        .action
        .replace("com.google.Chrome", "com.apple.Terminal");
    let mut edited = Pending {
        action_hash: action_hash(&action),
        action,
        ..made.clone()
    };
    edited.mac = key().seal(&edited.message());
    store(&root, &edited);
    assert_eq!(
        load(&root, &key(), &made.id, NOW),
        Err(RequestError::Malformed)
    );
}

/// #13963 reverse spoof: a `claude` request cannot carry text that reads
/// as a rendered computer grant, with or without leading padding.
#[test]
fn a_claude_request_cannot_copy_the_computer_render_prefix_13963() {
    let (_d, root) = root();
    let before = snapshot(&root);
    let rendered = crate::core::presence_computer::render(&computer_grant(), 1, 2);
    for action in [
        rendered.clone(),
        format!("  \n{rendered}"),
        format!("\u{200B}\u{202E}{rendered}"),
        "computer_grant".to_owned(),
    ] {
        let refused = create(
            &root,
            &key(),
            NewRequest {
                action: action.clone(),
                ..new_for(ARCHITECT)
            },
            TTL,
            NOW,
        );
        assert!(
            matches!(refused, Err(RequestError::OutOfBounds(_))),
            "{action:?}: {refused:?}"
        );
    }
    assert_eq!(snapshot(&root), before);
    let fine = NewRequest {
        action: "approve the computer_grant page".to_owned(),
        ..new_for(ARCHITECT)
    };
    create(&root, &key(), fine, TTL, NOW).expect("text that only mentions it is allowed");
}
