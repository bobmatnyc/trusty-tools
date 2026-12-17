//! Unit tests of the token shares and session names (#13676): the fold, the
//! registry dir, the registry read and the 60 s share cache.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::json;

use super::{ShareCache, fold, registry, sessions_dir};
use crate::tasks::track::token_ledger::TokenLedger;

/// 2026-11-20T12:00:00Z.
const NOW: f64 = 1_795_176_000.0;

/// Writes one registry entry `<sid>.json` naming tmux target `tmux`.
fn register(dir: &Path, sid: &str, tmux: &str) {
    std::fs::create_dir_all(dir).expect("registry dir");
    let doc = json!({"sessionId": sid, "tmux": tmux});
    std::fs::write(dir.join(format!("{sid}.json")), doc.to_string()).expect("registry entry");
}

/// A ledger at `NOW` over `<dir>/transcripts` holding one unattributed
/// turn (10 in, 5 out: 35 units) for session `sess1`.
fn ledger(dir: &Path) -> TokenLedger {
    let proj = dir.join("transcripts").join("proj");
    std::fs::create_dir_all(&proj).expect("project dir");
    let turn = json!({"type": "assistant", "timestamp": "2026-11-20T11:55:00Z",
                      "message": {"id": "m1", "usage": {"input_tokens": 10, "output_tokens": 5}}});
    std::fs::write(proj.join("sess1.jsonl"), format!("{turn}\n")).expect("transcript");
    let mut led = TokenLedger::new(&dir.join("transcripts"), None, Box::new(|| NOW));
    led.refresh(None);
    led
}

#[test]
fn fold_sums_sids_by_registry_name_and_keeps_unregistered_ids() {
    // #13676: `token_shares`: `out.setdefault(names.get(sid, sid), [0, 0])`,
    // summing units and unattributed units; the turn count is dropped.
    let share = BTreeMap::from([
        ("sid-a".to_owned(), (100.0, 25.0, 3)),
        ("sid-b".to_owned(), (50.0, 50.0, 1)),
        ("sid-orphan".to_owned(), (40.0, 10.0, 2)),
    ]);
    let names = BTreeMap::from([
        ("sid-a".to_owned(), "tm-alpha".to_owned()),
        ("sid-b".to_owned(), "tm-alpha".to_owned()),
    ]);
    let want = BTreeMap::from([
        ("tm-alpha".to_owned(), (150.0, 75.0)),
        ("sid-orphan".to_owned(), (40.0, 10.0)),
    ]);
    assert_eq!(fold(&share, &names), want);
}

#[test]
fn sessions_dir_prefers_the_env_then_the_config_dir() {
    // #13676: `token_watch.SESSIONS_DIR`: the env value, else the
    // claude-config sessions dir under the config dir (HOME by default).
    let tmp = tempfile::tempdir().expect("tmp");
    let home = tmp.path().to_string_lossy().into_owned();
    let h2 = home.clone();
    let h = home;
    let both = move |k: &str| match k {
        "SESSIONS_DIR" => Some("/tmp/sd".to_owned()),
        "HOME" => Some(h.clone()),
        _ => None,
    };
    assert_eq!(sessions_dir(&both), Ok(Some(PathBuf::from("/tmp/sd"))));
    let empty_override = move |k: &str| match k {
        "SESSIONS_DIR" => Some(String::new()),
        "HOME" => Some(h2.clone()),
        _ => None,
    };
    let want = tmp
        .path()
        .join(".trusty-tools/trusty-mpm/claude-config/sessions");
    assert_eq!(sessions_dir(&empty_override), Ok(Some(want)));
    // No HOME: no registry, and no panic.
    assert_eq!(
        sessions_dir(&|_: &str| -> Option<String> { None }),
        Ok(None)
    );
}

#[test]
fn registry_names_stay_unexpanded_and_a_missing_dir_is_empty() {
    // #13676: `live = &[]`: no tmux probe, so a name past tmux's 23-char
    // display cut is kept as the registry wrote it; `:`-less and empty-id
    // entries are skipped; a missing dir is `{}`.
    let tmp = tempfile::tempdir().expect("tmp");
    let dir = tmp.path().join("sessions");
    register(&dir, "sid-long", "tm-a-very-long-session-name:0.1");
    register(&dir, "sid-nocolon", "tm-plain");
    register(&dir, "", "tm-empty:0");
    std::fs::write(dir.join("broken.json"), "{not json").expect("broken entry");
    let want = BTreeMap::from([(
        "sid-long".to_owned(),
        "tm-a-very-long-session-name".to_owned(),
    )]);
    assert_eq!(registry(Some(&dir)), want);
    assert_eq!(registry(Some(&tmp.path().join("absent"))), BTreeMap::new());
    assert_eq!(registry(None), BTreeMap::new());
}

#[test]
fn share_cache_holds_for_sixty_seconds_of_the_threaded_now() {
    // #13676: `token_shares` recomputes when `t - stamp >= 60`; the stamp is
    // the `now` the views thread, and only a `shares()` call (Python's call)
    // moves it.
    let tmp = tempfile::tempdir().expect("tmp");
    let led = ledger(tmp.path());
    let dir = tmp.path().join("sessions");
    register(&dir, "sess1", "tm-alpha:0");
    let cache = ShareCache::new(Some(dir.clone()));
    cache.offer(&led, NOW);
    let first = cache.shares();
    assert_eq!(
        first,
        BTreeMap::from([("tm-alpha".to_owned(), (35.0, 35.0))])
    );
    // The registry renames the session; inside 60 s the cached map stands.
    register(&dir, "sess1", "tm-beta:0");
    cache.offer(&led, NOW + 59.0);
    assert_eq!(cache.shares(), first, "cached inside 60 s");
    // Offers move no stamp; the held map is taken by the next `shares()`.
    cache.offer(&led, NOW + 60.0);
    cache.offer(&led, NOW + 61.0);
    let renamed = BTreeMap::from([("tm-beta".to_owned(), (35.0, 35.0))]);
    assert_eq!(cache.shares(), renamed, "recomputed at 60 s");
    // Stamped at the taken offer's `now` (NOW + 60): fresh until NOW + 120.
    register(&dir, "sess1", "tm-gamma:0");
    cache.offer(&led, NOW + 119.0);
    assert_eq!(
        cache.shares(),
        renamed,
        "the stamp is the taken offer's now"
    );
    assert_eq!(
        cache.names().get("sess1").map(String::as_str),
        Some("tm-gamma")
    );
}

#[test]
fn no_registry_keys_every_share_by_its_session_id() {
    // #13676: no registry (no HOME, or no sessions dir): `names.get(sid, sid)`
    // keys each share by the Claude session id itself.
    let tmp = tempfile::tempdir().expect("tmp");
    let led = ledger(tmp.path());
    for cache in [
        ShareCache::new(None),
        ShareCache::new(Some(tmp.path().join("absent"))),
    ] {
        cache.offer(&led, NOW);
        assert_eq!(
            cache.shares(),
            BTreeMap::from([("sess1".to_owned(), (35.0, 35.0))])
        );
        assert_eq!(cache.names(), BTreeMap::new());
    }
}

#[test]
fn promotion_folds_by_the_registry_read_at_promotion() {
    // #13676: `token_shares` reads the registry when it is called, so a
    // share offered while sid `sess1` ran in tmux `a` and handed out after
    // it moved to `b` is keyed `b`, the name `names()` answers then.
    let tmp = tempfile::tempdir().expect("tmp");
    let led = ledger(tmp.path());
    let dir = tmp.path().join("sessions");
    register(&dir, "sess1", "a:0");
    let cache = ShareCache::new(Some(dir.clone()));
    cache.offer(&led, NOW);
    register(&dir, "sess1", "b:0");
    assert_eq!(
        cache.shares(),
        BTreeMap::from([("b".to_owned(), (35.0, 35.0))])
    );
    assert_eq!(cache.names().get("sess1").map(String::as_str), Some("b"));
}
