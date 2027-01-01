//! #13886: what the separate runs must not change in the old commands.
//!
//! Why: the live hooks still use the old commands and an old registry. These
//! tests pass before the change and after it.
//! What: the library's old command line over an invented registry.
//! Test: this file.

use serde_json::{Value, json};
use trusty_architect::secondary::cli::{Options, run};
use trusty_architect::writers::Outcome;

fn go(users: &std::path::Path, args: &[&str], input: &str) -> Outcome {
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    let mut stdin = || Ok(input.as_bytes().to_vec());
    let opts = Options {
        environ: vec![("SECONDARY_USERS_DIR".into(), users.display().to_string())],
        checkout: None,
        owner: "Pat".into(),
    };
    run(&args, &mut stdin, &opts)
}

/// `begin` stages a request, and the PM hook lets a message to a stranger go.
#[track_caller]
fn old_commands_work(entry: &Value) {
    let dir = tempfile::tempdir().unwrap();
    let other = json!({"name": "yy", "status": "active", "sessions": [], "classes": [],
        "channels": [{"kind": "g", "id": "sp2"}]});
    let reg = json!({"version": 1, "enabled": true, "users": [entry, other]});
    std::fs::write(dir.path().join("registry.json"), reg.to_string()).unwrap();
    let args = [
        "begin",
        "--user",
        "yy",
        "--channel",
        "g",
        "--space",
        "sp2",
        "--request-id",
        "r1",
        "--text",
        "hi",
    ];
    let out = go(dir.path(), &args, "");
    assert_eq!(
        (out.stdout.as_str(), out.code),
        ("[SECONDARY USER yy via g req r1] hi\n", 0),
        "{entry}: {}",
        out.stderr
    );
}

fn entry() -> Value {
    json!({"name": "zz", "status": "active", "sessions": [], "classes": [],
        "channels": [{"kind": "g", "id": "sp"}]})
}

#[test]
fn a_registry_without_sender_id_loads() {
    old_commands_work(&entry());
}

#[test]
fn a_registry_with_a_malformed_sender_id_loads() {
    for bad in [
        json!(null),
        json!(7),
        json!("zz-1"),
        json!("users/"),
        json!([]),
    ] {
        let mut e = entry();
        e["sender_id"] = bad;
        old_commands_work(&e);
    }
}

#[test]
fn pre_tool_allows_without_a_live_request() {
    let dir = tempfile::tempdir().unwrap();
    let out = go(
        dir.path(),
        &["pre-tool", "--role", "architect"],
        r#"{"tool_name": "Bash", "tool_input": {"command": "ls"}}"#,
    );
    assert_eq!((out.stdout.as_str(), out.code), ("", 0));
}

#[test]
fn the_old_command_line_does_not_know_the_run_commands() {
    let dir = tempfile::tempdir().unwrap();
    for verb in ["run-tool", "run-start"] {
        assert_eq!(go(dir.path(), &[verb], "{}").code, 2);
    }
}
