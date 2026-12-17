//! CLI test (#13701): with no model connector, the reviewing commands refuse
//! locally and `status` says how to configure one.
//!
//! Why: the owner ruling is that review stays off — no search, GitHub or model
//! request — until the user sets `OPENROUTER_API_KEY` or selects Bedrock with
//! `TRUSTY_REVIEW_PROVIDER=bedrock`. A unit test on the gate cannot show the
//! binary wires it in ahead of every client.
//! What: runs the built binary with a cleared environment and an empty HOME.
//! `run`, `compare` and `webhook-listen` must exit 1 with the status naming
//! both ways to configure. `run` must not print its posting banner, which is
//! the first thing `cmd_run` does, so no client was built. Proxy variables
//! point at a closed port, so any HTTP attempt could not succeed silently.
//! Test: this file IS the test.

use std::process::{Command, Output};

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
}
