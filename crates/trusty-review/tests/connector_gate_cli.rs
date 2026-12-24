//! CLI test (#13701): with no model connector, the reviewing commands refuse
//! locally and `status` says how to configure one.
//!
//! Why: the owner ruling is that review stays off until the user sets
//! `OPENROUTER_API_KEY` or selects Bedrock with `TRUSTY_REVIEW_PROVIDER=bedrock`.
//! A unit test on the gate cannot show the binary wires it in.
//! What: runs the built binary with a cleared environment and an empty HOME.
//! `run`, `compare`, `report` and `webhook-listen` must exit 1 with the status
//! naming both ways to configure. `run` must not print its posting banner, the
//! first thing `cmd_run` does, which shows the gate fires before the command
//! starts. `serve --stdio` must answer `initialize` and return the status for
//! `tools/call review_pr`. A Fireworks connector whose roles route to Bedrock
//! gets the same exit and surfaces with the Bedrock-route refusal. These tests
//! do not count outbound connections.
//! Test: this file IS the test.

use std::io::Write as _;
use std::process::{Command, Output, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_trusty-review");

/// Run the binary with an empty environment and HOME.
fn run_clean(args: &[&str], extra_env: &[(&str, &str)]) -> Output {
    let home = tempfile::tempdir().expect("tempdir");
    let mut cmd = Command::new(BIN);
    cmd.env_clear()
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join(".config"))
        .env("XDG_DATA_HOME", home.path().join(".local/share"))
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .current_dir(home.path())
        .args(args);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn trusty-review")
}

/// #13701: a Fireworks connector with no role model named: every role's
/// built-in id routes to Bedrock, which that connector did not choose.
const FIREWORKS_DEFAULT_ROLES: &[(&str, &str)] = &[
    ("FIREWORKS_API_KEY", "fw-13701"),
    ("TRUSTY_REVIEW_PROVIDER", "fireworks"),
];

/// The Bedrock-route refusal: names the roles, an id, and both ways on.
fn assert_refuses_bedrock_routes(stream: &str) {
    assert!(stream.contains("would run on AWS Bedrock"), "{stream}");
    assert!(stream.contains("  - reviewer: us."), "{stream}");
    assert!(stream.contains("TRUSTY_REVIEW_REVIEWER_MODEL"), "{stream}");
    assert!(
        stream.contains("TRUSTY_REVIEW_PROVIDER=bedrock"),
        "{stream}"
    );
    assert!(!stream.contains("fw-13701"), "the key must not print");
}

fn assert_names_both_ways(stream: &str) {
    assert!(stream.contains("no model connector"), "{stream}");
    assert!(stream.contains("OPENROUTER_API_KEY"), "{stream}");
    assert!(
        stream.contains("TRUSTY_REVIEW_PROVIDER=bedrock"),
        "{stream}"
    );
}

#[test]
fn run_without_a_connector_exits_non_zero_naming_both_ways() {
    let out = run_clean(&["run", "octo", "repo", "1"], &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "stderr:\n{stderr}");
    assert_names_both_ways(&stderr);
    assert!(
        !stderr.contains("posting:"),
        "cmd_run started before the connector gate:\n{stderr}"
    );

    // #13701: a Fireworks connector whose roles route to Bedrock refuses too.
    let out = run_clean(&["run", "octo", "repo", "1"], FIREWORKS_DEFAULT_ROLES);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "stderr:\n{stderr}");
    assert_refuses_bedrock_routes(&stderr);
    assert!(!stderr.contains("posting:"), "{stderr}");
}

#[test]
fn compare_and_webhook_listen_refuse_without_a_connector() {
    for args in [
        &["compare", "octo", "repo", "1"][..],
        &["webhook-listen"][..],
    ] {
        let out = run_clean(args, &[]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{args:?} stderr:\n{stderr}");
        assert_names_both_ways(&stderr);
    }
    // #13701: a Bedrock-routed role refuses on each preflight-gated command.
    for args in [
        &["compare", "octo", "repo", "1"][..],
        &["calibrate", "--corpus", "missing.jsonl"][..],
        &["webhook-listen"][..],
    ] {
        let out = run_clean(args, FIREWORKS_DEFAULT_ROLES);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{args:?} stderr:\n{stderr}");
        assert_refuses_bedrock_routes(&stderr);
    }
    // #13701: `compare`'s built-in model set is Bedrock ids; an OpenRouter
    // connector refuses it by name.
    let out = run_clean(
        &["compare", "octo", "repo", "1"],
        &[("OPENROUTER_API_KEY", "sk-or-v1-13701")],
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "stderr:\n{stderr}");
    assert!(stderr.contains("  - compared model: "), "{stderr}");
    assert!(!stderr.contains("sk-or-v1-13701"), "the key must not print");
}

#[test]
fn ambient_aws_credentials_do_not_turn_review_on() {
    let out = run_clean(
        &["status"],
        &[
            ("AWS_ACCESS_KEY_ID", "AKIA13701EXAMPLE"),
            ("AWS_SECRET_ACCESS_KEY", "secret-13701"),
            ("AWS_PROFILE", "default"),
        ],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "stdout:\n{stdout}");
    assert_names_both_ways(&stdout);
}

#[test]
fn status_names_the_configured_connector() {
    let cases = [
        (("OPENROUTER_API_KEY", "sk-or-v1-13701"), "OpenRouter"),
        (("TRUSTY_REVIEW_PROVIDER", "bedrock"), "AWS Bedrock"),
    ];
    for ((key, value), want) in cases {
        let out = run_clean(&["status"], &[(key, value)]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.code(), Some(0), "{key}: {stdout}");
        assert!(stdout.contains(want), "{key}: {stdout}");
        assert!(!stdout.contains("sk-or-v1-13701"), "the key must not print");
    }
    // #13701: `status` prints the refusal `run` would, and exits 1.
    let out = run_clean(&["status"], FIREWORKS_DEFAULT_ROLES);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "stdout:\n{stdout}");
    assert_refuses_bedrock_routes(&stdout);
}

#[test]
fn report_without_a_connector_exits_non_zero_naming_both_ways() {
    let dir = tempfile::tempdir().expect("tempdir");
    let manifest = dir.path().join("m.toml");
    std::fs::write(
        &manifest,
        "[report]\ntitle = \"T\"\n\n[[repositories]]\nname = \"A\"\npath = \"/x\"\n",
    )
    .expect("manifest");
    let path = manifest.to_str().expect("utf8 path");
    let out = run_clean(&["report", "--manifest", path], &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "stderr:\n{stderr}");
    assert_names_both_ways(&stderr);
    // #13701: a Bedrock-routed role refuses the report too.
    let out = run_clean(&["report", "--manifest", path], FIREWORKS_DEFAULT_ROLES);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "stderr:\n{stderr}");
    assert_refuses_bedrock_routes(&stderr);
}

#[test]
fn serve_stdio_answers_initialize_and_refuses_review_pr() {
    let message = serve_stdio_review_pr_error(&[]);
    assert!(message.contains("no model connector"), "{message}");
    assert!(
        message.contains("TRUSTY_REVIEW_PROVIDER=bedrock"),
        "{message}"
    );
    // #13701: a Bedrock-routed role refuses the tools; `initialize` still answers.
    assert_refuses_bedrock_routes(&serve_stdio_review_pr_error(FIREWORKS_DEFAULT_ROLES));
}

/// Send `initialize` and `review_pr` to `serve --stdio`; assert `initialize`
/// answered and return the `review_pr` error message.
fn serve_stdio_review_pr_error(extra_env: &[(&str, &str)]) -> String {
    let home = tempfile::tempdir().expect("tempdir");
    let mut cmd = Command::new(BIN);
    cmd.args(["serve", "--stdio"])
        .env_clear()
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join(".config"))
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("RUST_LOG", "off")
        .current_dir(home.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("spawn serve --stdio");
    {
        let mut stdin = child.stdin.take().expect("stdin");
        let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#;
        let call = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"review_pr","arguments":{"owner":"o","repo":"r","pr":1}}}"#;
        writeln!(stdin, "{init}\n{call}").expect("write requests");
    } // stdin closed: the loop answers both lines, then exits on EOF.
    let out = child.wait_with_output().expect("serve output");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let replies: Vec<serde_json::Value> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("JSON-RPC line"))
        .collect();
    assert_eq!(replies.len(), 2, "stdout:\n{stdout}");
    assert_eq!(replies[0]["result"]["serverInfo"]["name"], "trusty-review");
    replies[1]["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}
