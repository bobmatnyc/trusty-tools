//! Unit tests for `plans_cli` (#12865): binary lookup, argument mapping,
//! the refusal message and the plan-id rule.

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use super::InstanceId;
use super::plans_cli::{CreateBody, add_args, cli_message, resolve_ta, valid_plan_id};

fn executable(path: &Path) {
    std::fs::write(path, "#!/bin/sh\n").expect("write");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

#[test]
fn ta_beside_the_console_wins_over_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (console_dir, path_dir) = (dir.path().join("console"), dir.path().join("path"));
    std::fs::create_dir_all(&console_dir).expect("mkdir");
    std::fs::create_dir_all(&path_dir).expect("mkdir");
    executable(&path_dir.join("ta"));
    let exe = console_dir.join("trusty-console");
    let path = OsString::from(path_dir.as_os_str());
    // Nothing beside the console: PATH.
    assert_eq!(
        resolve_ta(Some(&exe), Some(&path)),
        Some(path_dir.join("ta"))
    );
    // A non-executable file beside it is skipped.
    std::fs::write(console_dir.join("ta"), "").expect("write");
    assert_eq!(
        resolve_ta(Some(&exe), Some(&path)),
        Some(path_dir.join("ta"))
    );
    executable(&console_dir.join("ta"));
    assert_eq!(
        resolve_ta(Some(&exe), Some(&path)),
        Some(console_dir.join("ta"))
    );
}

#[test]
fn no_ta_anywhere_is_none() {
    let dir = tempfile::tempdir().expect("tempdir");
    let exe = dir.path().join("trusty-console");
    let path = OsString::from(dir.path().as_os_str());
    assert_eq!(resolve_ta(Some(&exe), Some(&path)), None);
    assert_eq!(resolve_ta(None, None), None);
}

#[test]
fn a_create_body_maps_to_ta_plan_add_arguments() {
    let id = InstanceId::parse("izzie").expect("id");
    let head = [
        "plan",
        "add",
        "--assistant",
        "izzie",
        "--instruction",
        "do it",
    ];
    for (rule, tail) in [
        (
            r#"{"kind":"once","at":"2027-01-01T09:00"}"#,
            vec!["--once", "2027-01-01T09:00"],
        ),
        (r#"{"kind":"every","secs":1800}"#, vec!["--every", "30m"]),
        (r#"{"kind":"every","secs":7200}"#, vec!["--every", "2h"]),
        (r#"{"kind":"every","secs":0}"#, vec!["--every", "0m"]),
        (r#"{"kind":"hourly"}"#, vec!["--hourly"]),
        (r#"{"kind":"daily","at":"07:30"}"#, vec!["--daily", "07:30"]),
        (
            r#"{"kind":"weekly","weekday":"monday","at":"07:30"}"#,
            vec!["--weekly", "monday", "07:30"],
        ),
        (
            r#"{"kind":"monthly","day":1,"at":"09:00"}"#,
            vec!["--monthly", "1", "09:00"],
        ),
    ] {
        let body: CreateBody =
            serde_json::from_str(&format!(r#"{{"instruction":"do it","rule":{rule}}}"#))
                .expect(rule);
        let mut want: Vec<&str> = head.to_vec();
        want.extend(tail);
        want.push("--json");
        let want: Vec<OsString> = want.into_iter().map(OsString::from).collect();
        assert_eq!(add_args(&id, &body).expect(rule), want, "{rule}");
    }
    let body: CreateBody = serde_json::from_str(
        r#"{"instruction":"do it","title":"T","tz":"UTC","monitor":true,"rule":{"kind":"hourly"}}"#,
    )
    .expect("body");
    let got = add_args(&id, &body).expect("args");
    let tail: Vec<OsString> = [
        "--title",
        "T",
        "--hourly",
        "--tz",
        "UTC",
        "--monitor",
        "--json",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    assert_eq!(got[6..], tail[..]);
    let part_minute: CreateBody =
        serde_json::from_str(r#"{"instruction":"x","rule":{"kind":"every","secs":90}}"#)
            .expect("body");
    assert!(add_args(&id, &part_minute).is_err());
}

#[test]
fn the_cli_message_drops_usage_and_paths() {
    let root = Path::new("/srv/sandbox/assistants");
    assert_eq!(
        cli_message(
            "Error: `--when` given twice\n\nusage: ta plan add …\n",
            root
        ),
        "`--when` given twice"
    );
    assert_eq!(
        cli_message(
            "WARN something\nError: unknown assistant `x` (no home at /srv/sandbox/assistants/x)\n",
            root
        ),
        "unknown assistant `x` (no home at <assistants root>/x)"
    );
    assert_eq!(cli_message("", root), "ta refused the request");
    assert_eq!(
        cli_message(&format!("Error: {}", "é".repeat(900)), root)
            .chars()
            .count(),
        500
    );
}

#[test]
fn plan_ids_cannot_read_as_flags() {
    for good in ["a1b2c3d4e5f6", "plan_1", "x-y"] {
        assert!(valid_plan_id(good), "{good}");
    }
    for bad in [
        "",
        "-x",
        "--json",
        "_a",
        "A1",
        "a/b",
        "a b",
        &"a".repeat(65),
    ] {
        assert!(!valid_plan_id(bad), "{bad}");
    }
}
