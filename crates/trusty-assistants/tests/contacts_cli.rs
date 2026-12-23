//! `ta contacts` against the built binary (#13436).
//!
//! Why: the exit codes (0 ok, 2 refused, 1 store failure), the reopened
//! store and the import preview are only observable through the real binary.
//! Every run is under a temporary `$HOME` holding one instance home. Every
//! address is under example.com or example.net; every id is letters only.
//! Test: this file IS the test.

mod common;

use std::path::{Path, PathBuf};
use std::process::Output;

use serde_json::{Value, json};
use tempfile::TempDir;

const ACCOUNT: &str = "owner@example.com";

/// A home whose `trusty-agents` holds `demo-a`.
fn home() -> TempDir {
    let home = tempfile::tempdir().expect("home");
    let dir = home.path().join("trusty-agents").join("demo-a");
    std::fs::create_dir_all(&dir).expect("instance");
    std::fs::write(dir.join("instructions.md"), "You help.\n").expect("md");
    home
}

fn store_of(home: &TempDir) -> PathBuf {
    home.path()
        .join("trusty-agents")
        .join("demo-a")
        .join("stores")
        .join("contacts.jsonl")
}

fn ta(home: &TempDir, args: &[&str]) -> Output {
    let mut words = vec!["contacts"];
    words.extend_from_slice(args);
    words.extend_from_slice(&["--assistant", "demo-a"]);
    common::ta(home).args(&words).output().expect("run ta")
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// The one JSON value a run printed; exit 0 required.
fn json_of(out: &Output) -> Value {
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(out));
    serde_json::from_slice(&out.stdout).expect("json")
}

/// Write `value` to `name` in `home` and return its path as text.
fn file(home: &TempDir, name: &str, value: &Value) -> String {
    let path = home.path().join(name);
    std::fs::write(&path, value.to_string()).expect("write");
    path.display().to_string()
}

fn header(name: &str, value: &str) -> Value {
    json!({ "name": name, "value": value })
}

/// A Gmail fixture: one sent message to ada, one received from cy.
fn fixture() -> Value {
    json!({
        "account": ACCOUNT,
        "messages": [
            {
                "id": "msga",
                "labelIds": ["SENT"],
                "internalDate": "1765000000000",
                "payload": { "headers": [header("From", ACCOUNT), header("To", "Ada <ada@example.com>")] },
            },
            {
                "id": "msgb",
                "labelIds": ["INBOX"],
                "internalDate": "1765100000000",
                "payload": { "headers": [header("From", "cy@example.net"), header("To", ACCOUNT)] },
            },
        ],
    })
}

fn bytes(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_default()
}

/// Why: criteria 1, 2 and 4 through the binary — ingest twice adds nothing,
/// list shows ada's first send as provisional Tier 1 with its reason, import previews without writing and
/// applies once.
#[test]
fn ingest_list_and_import_round_trip() {
    let home = home();
    let fixture = file(&home, "work.json", &fixture());
    let ingest = ["ingest", "--table", "work", "--fixture", &fixture, "--json"];
    assert_eq!(json_of(&ta(&home, &ingest))["added"], 2);
    let again = json_of(&ta(&home, &ingest));
    assert_eq!(
        (again["added"].clone(), again["already"].clone()),
        (json!(0), json!(2))
    );

    let list = json_of(&ta(&home, &["list", "--tier", "1", "--json"]));
    let contacts = list["contacts"].as_array().expect("contacts");
    assert_eq!(contacts.len(), 1);
    assert_eq!(contacts[0]["email"], "ada@example.com");
    // #13436: a first send is sent_to only, so Tier 1 is provisional.
    assert_eq!(
        (
            contacts[0]["sent_to"].clone(),
            contacts[0]["replied_to"].clone()
        ),
        (json!(true), json!(false))
    );
    assert_eq!(contacts[0]["tiers"][0]["basis"], "provisional");
    assert!(
        contacts[0]["tiers"][0]["reason"]
            .as_str()
            .expect("reason")
            .starts_with("you sent mail to this address")
    );

    let export = json_of(&ta(&home, &["export"]));
    assert_eq!(export["version"], 1);
    let mut edited = export.clone();
    edited["contacts"][1]["tier1"] = json!("on");
    let import = file(&home, "import.json", &edited);
    let before = bytes(&store_of(&home));
    let preview = json_of(&ta(&home, &["import", "--file", &import, "--json"]));
    assert_eq!(preview["applied"], false);
    assert_eq!(preview["plan"]["changes"][0]["email"], "cy@example.net");
    assert_eq!(bytes(&store_of(&home)), before, "a preview wrote");
    let applied = json_of(&ta(
        &home,
        &["import", "--file", &import, "--apply", "--json"],
    ));
    assert_eq!(applied["applied"], true);
    let after = bytes(&store_of(&home));
    assert_ne!(after, before);
    let twice = json_of(&ta(
        &home,
        &["import", "--file", &import, "--apply", "--json"],
    ));
    assert_eq!(twice["plan"]["changes"], json!([]));
    assert_eq!(bytes(&store_of(&home)), after, "a second apply wrote");
}

/// Why: criterion 4 — an import with a conflict is refused (exit 2) and
/// writes nothing; the store is not even created.
#[test]
fn an_import_with_problems_exits_2_and_writes_nothing() {
    let home = home();
    let doc = json!({
        "schema": "trusty-assistants.contacts",
        "version": 1,
        "contacts": [
            { "table": "work", "email": "ada@example.com" },
            { "table": "work", "email": "ada@example.com", "name": "Again" },
        ],
    });
    let import = file(&home, "import.json", &doc);
    let out = ta(&home, &["import", "--file", &import, "--apply"]);
    assert_eq!(out.status.code(), Some(2), "stderr: {}", stderr(&out));
    assert!(
        stderr(&out).contains("a second entry for ada@example.com"),
        "{}",
        stderr(&out)
    );
    assert!(
        !store_of(&home).exists(),
        "a refused import created the store"
    );
}

/// Why: #13436 — a store holding a newer build's line (`v:2`) and one of an
/// unknown kind: every verb that reads before writing names them in its
/// `--json` output or its refusal, `ingest`, `threshold` and
/// `import --apply` exit 2 and write nothing, and `--allow-unread-lines`
/// writes and still reports them.
#[test]
fn writes_over_unread_lines_exit_2_and_every_read_warns() {
    let home = home();
    let fixture = file(&home, "work.json", &fixture());
    let ingest = ["ingest", "--table", "work", "--fixture", &fixture, "--json"];
    assert_eq!(json_of(&ta(&home, &ingest))["added"], 2);
    let store = store_of(&home);
    let mut text = String::from_utf8(bytes(&store)).expect("utf8");
    text.push_str(
        r#"{"v":2,"kind":"contact_set","table":"work","email":"bob@example.com","tier2":"off"}"#,
    );
    text.push('\n');
    text.push_str(r#"{"v":1,"kind":"tier3_label","email":"ada@example.com"}"#);
    text.push('\n');
    std::fs::write(&store, text).expect("write");
    let before = bytes(&store);
    let unread = "store line 3: skipped a `contact_set` record of version 2";

    let doc = json!({
        "schema": "trusty-assistants.contacts",
        "version": 1,
        "contacts": [{ "table": "work", "email": "bob@example.com", "tier2": "on" }],
    });
    let import = file(&home, "import.json", &doc);
    let preview = json_of(&ta(&home, &["import", "--file", &import, "--json"]));
    assert_eq!(preview["plan"]["unread_lines"], 2);
    let first = preview["plan"]["warnings"][0].as_str().expect("warning");
    assert!(first.starts_with(unread), "{first}");
    let threshold = json_of(&ta(&home, &["threshold", "--json"]));
    assert_eq!(threshold["warnings"].as_array().expect("warnings").len(), 2);

    for args in [
        &["import", "--file", &import, "--apply"][..],
        &ingest[..],
        &["threshold", "--messages", "3"][..],
    ] {
        let out = ta(&home, args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", stderr(&out));
        assert!(stderr(&out).contains(unread), "{args:?}: {}", stderr(&out));
        assert!(
            stderr(&out).contains("--allow-unread-lines"),
            "{}",
            stderr(&out)
        );
    }
    assert_eq!(bytes(&store), before, "a refused write wrote");

    let mut allowed = ingest.to_vec();
    allowed.push("--allow-unread-lines");
    let report = json_of(&ta(&home, &allowed));
    let first = report["warnings"][0].as_str().expect("warning");
    assert!(first.starts_with(unread), "{first}");
}
