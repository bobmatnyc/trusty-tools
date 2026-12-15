//! #13300: unit tests of the panel's task ids, state file, owner gate and text checks.

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;

use crate::panel::{PanelError, load_config};
use crate::panel_owner::{ConfigOwnerGate, OwnerGate, OwnerList, OwnerQuery, parse_owner_list};
use crate::panel_send::{MAX_TEXT, check_text, check_thread};
use crate::panel_state::{self, ALPHABET, PanelState, first_free, iso, mmdd, slot};

fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).expect("chmod");
    dir
}

#[test]
fn task_ids_are_first_free_and_skip_00_l_and_o() {
    let mut state = PanelState::default();
    let first = state.task_for("a", "p", "1211").expect("mint");
    assert_eq!(first, "pn-T01@1211");
    let second = state.task_for("b", "p", "1211").expect("mint");
    assert_eq!(second, "pn-T02@1211");
    // Every slot is two alphabet digits, never `00`, never `l` or `o`.
    let all: Vec<String> = (1..ALPHABET.len() * ALPHABET.len()).map(slot).collect();
    assert_eq!(all.len(), 1155);
    assert!(
        all.iter()
            .all(|s| s != "00" && !s.contains('l') && !s.contains('o'))
    );
    assert_eq!(all.iter().collect::<HashSet<_>>().len(), all.len());
    // First-free: a freed low slot is taken before a higher one.
    state.threads.retain(|t| t.thread != "a");
    assert_eq!(
        state.task_for("c", "p", "1212").expect("mint"),
        "pn-T01@1212"
    );
    // `k` is followed by `m` (no `l`); after `n` comes `p` (no `o`).
    let used: HashSet<String> = (1..=20).map(slot).collect();
    assert_eq!(first_free(&used).as_deref(), Some("0m"));
    let used: HashSet<String> = (1..=22).map(slot).collect();
    assert_eq!(first_free(&used).as_deref(), Some("0p"));
    // Exhaustion is an error, not a wrap to `00`.
    let full: HashSet<String> = all.into_iter().collect();
    assert_eq!(first_free(&full), None);
}

#[test]
fn a_thread_keeps_its_task_id() {
    let mut state = PanelState::default();
    let id = state.task_for("t1", "p1", "1211").expect("mint");
    state.task_for("t2", "p1", "1211").expect("mint");
    // Same profile and thread on a later day: the same id.
    assert_eq!(state.task_for("t1", "p1", "1225").expect("reuse"), id);
    // Another profile with the same thread name gets its own thread and id.
    let other = state.task_for("t1", "p2", "1211").expect("mint");
    assert_ne!(other, id);
    assert_eq!(state.thread_of(&id).map(|t| t.profile.as_str()), Some("p1"));
    assert_eq!(state.threads.len(), 3);
}

#[test]
fn state_round_trips_and_a_shared_file_is_refused() {
    let dir = private_dir();
    assert_eq!(
        panel_state::load(dir.path()).expect("empty"),
        PanelState::default()
    );
    let mut state = PanelState::default();
    state.task_for("t", "p", "0101").expect("mint");
    state.record_row(panel_state::RowRecord {
        row_id: "r1".into(),
        sha256: "ab".into(),
        owner: false,
        thread: "t".into(),
        task_id: "pn-T01@0101".into(),
    });
    state.delivered.push("x".into());
    panel_state::save(dir.path(), &state).expect("save");
    let path = dir.path().join(panel_state::STATE_FILE);
    let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    assert_eq!(panel_state::load(dir.path()).expect("load"), state);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("chmod");
    assert!(matches!(
        panel_state::load(dir.path()),
        Err(PanelError::StateUnavailable)
    ));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("chmod");
    fs::write(&path, b"{not json").expect("corrupt");
    assert!(matches!(
        panel_state::load(dir.path()),
        Err(PanelError::StateUnavailable)
    ));
}

/// Ask the production gate whether `email`, on an active port, is an owner.
fn owner_for(owners: &OwnerList, email: &str) -> bool {
    ConfigOwnerGate.is_owner(&OwnerQuery {
        port_active: true,
        paired_email: email,
        owners,
    })
}

#[test]
fn owner_gate_fails_closed() {
    let gate = ConfigOwnerGate;
    let owner = OwnerList::Listed(vec!["Owner@Example.com".into()]);
    let ask = |active, email, owners: &OwnerList| {
        gate.is_owner(&OwnerQuery {
            port_active: active,
            paired_email: email,
            owners,
        })
    };
    assert!(ask(true, "owner@example.com", &owner));
    assert!(!ask(false, "owner@example.com", &owner));
    assert!(!ask(true, "other@example.com", &owner));
    assert!(!ask(true, "", &owner));
    assert!(!ask(true, "owner@example.com", &OwnerList::Corrupt));
    let parse = |v: serde_json::Value| parse_owner_list(&v);
    assert_eq!(
        parse(serde_json::json!(["owner@example.com"])),
        OwnerList::Listed(vec!["owner@example.com".into()])
    );
    for bad in [
        serde_json::json!([]),
        serde_json::json!("owner@example.com"),
        serde_json::json!([""]),
        serde_json::json!(["no-at-sign"]),
        serde_json::json!([" owner@example.com"]),
        serde_json::json!([7]),
        serde_json::json!(null),
    ] {
        assert_eq!(parse(bad.clone()), OwnerList::Corrupt, "{bad}");
    }
}

#[test]
fn owner_list_accepts_n_addresses() {
    let parse = |v: serde_json::Value| parse_owner_list(&v);
    let one = parse(serde_json::json!(["a@example.com"]));
    assert!(owner_for(&one, "a@example.com"));
    assert!(!owner_for(&one, "b@example.com"));
    let two = parse(serde_json::json!(["a@example.com", "B@Example.com"]));
    assert_eq!(
        two,
        OwnerList::Listed(vec!["a@example.com".into(), "B@Example.com".into()])
    );
    assert!(owner_for(&two, "a@example.com"));
    assert!(owner_for(&two, "b@example.com"));
    assert!(!owner_for(&two, "c@example.com"));
    let dup = parse(serde_json::json!(["a@example.com", "a@example.com"]));
    assert_ne!(dup, OwnerList::Corrupt);
    assert!(owner_for(&dup, "a@example.com"));
    assert!(!owner_for(&dup, "b@example.com"));
}

#[test]
fn owner_list_malformed_refuses_everyone() {
    let parse = |v: serde_json::Value| parse_owner_list(&v);
    for bad in [
        serde_json::json!([]),
        serde_json::json!(["a@example.com", 7]),
        serde_json::json!(["a@example.com", null]),
        serde_json::json!(["a@example.com", "no-at-sign"]),
        serde_json::json!("a@example.com"),
        serde_json::json!({"a": "a@example.com"}),
    ] {
        let owners = parse(bad.clone());
        assert_eq!(owners, OwnerList::Corrupt, "{bad}");
        assert!(!owner_for(&owners, "a@example.com"), "{bad}");
    }
    // Unparseable JSON never reaches the gate: the config load refuses.
    let dir = private_dir();
    let path = dir.path().join(crate::panel::CONFIG_FILE);
    let body = r#"{"architect_inbox":"/tmp/x","owner_emails":["a@example.com",]"#;
    fs::write(&path, body).expect("write");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("chmod");
    assert!(matches!(
        load_config(dir.path()),
        Err(PanelError::NotConfigured)
    ));
}

#[test]
fn text_checks_match_architect_mcp() {
    assert!(check_text("hello\tthere\r\nok").is_ok());
    assert!(check_text(&"é".repeat(MAX_TEXT)).is_ok());
    assert!(check_text(&"é".repeat(MAX_TEXT + 1)).is_err());
    assert!(check_text("   \n").is_err());
    for c in ['\0', '\x08', '\x0b', '\x0c', '\x0e', '\x1f', '\x7f'] {
        assert!(check_text(&format!("a{c}b")).is_err(), "{c:?}");
    }
    assert!(check_thread("main-1.a_b").is_ok());
    assert!(check_thread("").is_err());
    assert!(check_thread(&"a".repeat(65)).is_err());
    assert!(check_thread("a/b").is_err());
}

#[test]
fn config_needs_both_keys_and_a_private_file() {
    let dir = private_dir();
    let path = dir.path().join(crate::panel::CONFIG_FILE);
    assert!(matches!(
        load_config(dir.path()),
        Err(PanelError::NotConfigured)
    ));
    let write = |body: &str, mode| {
        fs::write(&path, body).expect("write");
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).expect("chmod");
    };
    write(r#"{"owner_emails":["owner@example.com"]}"#, 0o600);
    assert!(matches!(
        load_config(dir.path()),
        Err(PanelError::NotConfigured)
    ));
    write(r#"{"architect_inbox":"/tmp/x"}"#, 0o600);
    assert!(matches!(
        load_config(dir.path()),
        Err(PanelError::NotConfigured)
    ));
    write(
        r#"{"architect_inbox":"rel/x","owner_emails":["owner@example.com"]}"#,
        0o600,
    );
    assert!(matches!(
        load_config(dir.path()),
        Err(PanelError::NotConfigured)
    ));
    let good = r#"{"architect_inbox":"/tmp/x","owner_emails":["owner@example.com"]}"#;
    write(good, 0o644);
    assert!(matches!(
        load_config(dir.path()),
        Err(PanelError::NotConfigured)
    ));
    write(good, 0o600);
    let config = load_config(dir.path()).expect("configured");
    assert_eq!(
        config.owners,
        OwnerList::Listed(vec!["owner@example.com".into()])
    );
    write("{oops", 0o600);
    assert!(matches!(
        load_config(dir.path()),
        Err(PanelError::NotConfigured)
    ));
}

#[test]
fn dates_are_utc_civil() {
    assert_eq!(iso(0.0), "1970-01-01T00:00:00Z");
    assert_eq!(iso(1_790_000_000.25), "2026-09-21T14:13:20Z");
    assert_eq!(mmdd(1_790_000_000.0), "0921");
    // 2024-02-29 (leap day) 23:59:59 UTC.
    assert_eq!(iso(1_709_251_199.0), "2024-02-29T23:59:59Z");
    assert_eq!(mmdd(1_709_251_200.0), "0301");
}

#[test]
fn an_issued_task_id_is_never_minted_again() {
    let dir = private_dir();
    let mut state = PanelState::default();
    // Fill day 1211, then push every 1211 thread out by LRU with later-day threads.
    for n in 0..1155 {
        state
            .task_for(&format!("a{n}"), "owner", "1211")
            .expect("mint");
    }
    for n in 0..panel_state::MAX_THREADS {
        state
            .task_for(&format!("b{n}"), "owner", &format!("02{:02}", 1 + n / 1155))
            .expect("mint");
    }
    assert!(
        !state.threads.iter().any(|t| t.task_id.ends_with("@1211")),
        "every 1211 thread was evicted"
    );
    // Eviction, or the same MMDD a year later, must not hand out pn-T01@1211 again;
    // with no never-issued slot left the day fails closed, also after a restart.
    let again = state.task_for("late", "guest", "1211");
    assert!(
        matches!(again, Err(PanelError::TaskIdsExhausted)),
        "re-issued {again:?}"
    );
    panel_state::save(dir.path(), &state).expect("save");
    let mut loaded = panel_state::load(dir.path()).expect("load");
    let again = loaded.task_for("late", "guest", "1211");
    assert!(
        matches!(again, Err(PanelError::TaskIdsExhausted)),
        "re-issued after restart {again:?}"
    );
    // A single evicted id is skipped, not reused: day 1213 keeps minting past it.
    let mut state = PanelState::default();
    let first = state.task_for("x", "owner", "1213").expect("mint");
    for n in 0..panel_state::MAX_THREADS {
        state
            .task_for(&format!("c{n}"), "owner", &format!("03{:02}", 1 + n / 1155))
            .expect("mint");
    }
    let next = state.task_for("y", "guest", "1213").expect("mint");
    assert_eq!(first, "pn-T01@1213");
    assert_eq!(next, "pn-T02@1213", "evicted id not re-minted");
}
