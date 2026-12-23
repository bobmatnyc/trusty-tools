//! Unit tests of the key-names view (#12717 PR3a-1): the parser, the owner
//! grouping and the cache, over a fake `tm secrets list`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use super::{
    KeyNames, KeyRunner, Name, ProjectEntry, SLOT_LOST, parse_list, project_row, slot_entry,
};
use crate::clock::{Clock, FakeClock};
use crate::dashboard::views::text;
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::get;

const LISTING: &str = "\
ignored line before any header
proj-a (Project):
  API_KEY
  OTHER_KEY (push-only for agents)
  sk-live-abc123 extra words
  KEY=value
  not a key
acme (Owner):
  ORG_TOKEN
";

#[test]
fn parse_list_keeps_names_and_drops_every_other_line() {
    let got = parse_list(LISTING);
    assert_eq!(got.len(), 2);
    assert_eq!((got[0].vault.as_str(), got[0].owner), ("proj-a", false));
    let name = |n: &str, push_only| Name {
        name: n.to_owned(),
        push_only,
    };
    assert_eq!(
        got[0].names,
        vec![name("API_KEY", false), name("OTHER_KEY", true)],
        "a value-shaped line, a `=` line and prose are dropped"
    );
    assert_eq!((got[1].vault.as_str(), got[1].owner), ("acme", true));
    assert_eq!(got[1].names, vec![name("ORG_TOKEN", false)]);
    assert!(parse_list("  API_KEY\nno header (here)\n").is_empty());
    assert_eq!(parse_list("v (Project):\n  (no keys)\n")[0].names, vec![]);
}

fn projects_answer() -> String {
    json!({
        "projects": [
            {"id": "p1", "label": "acme/app", "owner": "acme", "no_github_url": false, "scanned": true, "root": "/r1"},
            {"id": "p2", "label": "p2", "owner": null, "no_github_url": true, "scanned": false, "root": null},
            {"id": "p3", "label": "zeta/lib", "owner": "zeta", "no_github_url": false, "scanned": true, "root": "/r3"},
            {"id": "p4", "label": "p4", "owner": null, "no_github_url": true, "scanned": true, "root": "/r4"},
            {"label": "no id", "scanned": true, "root": "/r5"}
        ],
        "registry_error": null
    })
    .to_string()
}

fn runner(calls: &Arc<AtomicUsize>) -> KeyRunner {
    let calls = Arc::clone(calls);
    Arc::new(move |root: &str| {
        calls.fetch_add(1, Ordering::SeqCst);
        match root {
            "/r1" => (Some(0), LISTING.to_owned()),
            "/r3" => (Some(2), "zeta (Project):\n  SHOULD_NOT_APPEAR\n".to_owned()),
            "/r4" => (Some(0), "no headers, only a value\n  hunter2\n".to_owned()),
            _ => (None, String::new()),
        }
    })
}

fn view(calls: &Arc<AtomicUsize>) -> (KeyNames, Arc<FakeClock>) {
    let clock = Arc::new(FakeClock::new(1_764_700_000.0));
    let c: Arc<dyn Clock + Send + Sync> = clock.clone();
    (KeyNames::new(runner(calls), c), clock)
}

#[test]
fn key_names_groups_by_owner_and_never_returns_a_value() {
    let calls = Arc::new(AtomicUsize::new(0));
    let (v, _) = view(&calls);
    let body = v.get(&|| Ok(projects_answer()), false).expect("answer");
    for leak in [
        "sk-live",
        "KEY=value",
        "hunter2",
        "SHOULD_NOT_APPEAR",
        "not a key",
    ] {
        assert!(!body.contains(leak), "{leak} leaked: {body}");
    }
    let j: Value = serde_json::from_str(&body).expect("JSON");
    let owners = j["owners"].as_array().expect("owners");
    let keys: Vec<&str> = owners
        .iter()
        .map(|o| o["key"].as_str().expect("key"))
        .collect();
    assert_eq!(keys, ["acme", "zeta", "~none"], "sorted, ~none last");
    assert_eq!(owners[0]["vaults"][0]["vault"], "acme");
    assert_eq!(owners[0]["vaults"][0]["names"][0]["name"], "ORG_TOKEN");
    let p1 = &owners[0]["projects"][0];
    assert_eq!(p1["vault"], "proj-a");
    assert_eq!(
        p1["names"][1],
        json!({"name": "OTHER_KEY", "push_only": true})
    );
    assert_eq!(p1["error"], Value::Null);
    assert_eq!(
        owners[1]["projects"][0]["error"],
        "Not listed: `tm secrets list` exited 2. Run it in the project folder for the reason."
    );
    assert_eq!(owners[2]["owner"], Value::Null);
    let none: Vec<&str> = owners[2]["projects"]
        .as_array()
        .expect("projects")
        .iter()
        .map(|p| p["error"].as_str().expect("error"))
        .collect();
    assert_eq!(none.len(), 2, "p2 and p4; the row with no id is skipped");
    assert!(none[0].contains("folder was not found"), "{none:?}");
    assert!(none[1].contains("printed no project vault"), "{none:?}");
    assert_eq!(j["registry_error"], Value::Null);
    assert_eq!(j["at"], "2025-12-02T18:26:40Z");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        3,
        "only scanned rows with an id run tm"
    );
}

#[test]
fn key_names_cache_serves_within_the_ttl_and_refresh_rebuilds() {
    let calls = Arc::new(AtomicUsize::new(0));
    let (v, clock) = view(&calls);
    let first = v.get(&|| Ok(projects_answer()), false).expect("first");
    let n = calls.load(Ordering::SeqCst);
    let again = v
        .get(
            &|| Err(crate::dashboard::views::ViewsError::new("X", "unread")),
            false,
        )
        .expect("cached, the projects source is not read");
    assert_eq!((again, calls.load(Ordering::SeqCst)), (first.clone(), n));
    v.get(&|| Ok(projects_answer()), true).expect("refresh");
    assert_eq!(calls.load(Ordering::SeqCst), 2 * n, "refresh runs tm again");
    clock.sleep(Duration::from_secs(61));
    v.get(&|| Ok(projects_answer()), false).expect("stale");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        3 * n,
        "a stale answer rebuilds"
    );
}

#[test]
fn poisoned_or_empty_slot_yields_the_project_error_row() {
    let p = loads(r#"{"id": "p9", "label": "acme/app"}"#).expect("project");
    let listed = project_row(&p, text("proj"), PyValue::List(Vec::new()), PyValue::Null);
    let poisoned: Mutex<Option<ProjectEntry>> = Mutex::new(Some((listed, Vec::new())));
    std::thread::scope(|s| {
        let held = s.spawn(|| {
            let _guard = poisoned.lock();
            panic!("poison the slot");
        });
        assert!(held.join().is_err(), "the holder panicked");
    });
    assert!(poisoned.is_poisoned());
    let empty: Mutex<Option<ProjectEntry>> = Mutex::new(None);
    for (case, slot) in [("poisoned", poisoned), ("empty", empty)] {
        let (row, owner_vaults) = slot_entry(&p, slot);
        assert_eq!(get(&row, "id"), Some(&text("p9")), "{case}");
        assert_eq!(get(&row, "label"), Some(&text("acme/app")), "{case}");
        assert_eq!(get(&row, "vault"), Some(&PyValue::Null), "{case}");
        assert_eq!(get(&row, "error"), Some(&text(SLOT_LOST)), "{case}");
        assert!(owner_vaults.is_empty(), "{case}");
    }
}
