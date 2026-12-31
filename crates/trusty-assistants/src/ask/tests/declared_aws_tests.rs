//! #14745: an assistant's declared `[llm] aws_profile` reaches its client.
//!
//! The agent configs sit in a temporary agent directory passed to the
//! `_in` functions, so no real agent config is read. `TCODE_MOCK_LLM` is set
//! empty (the live client) and the AWS file variables point at absent temp
//! files, under `serial`; `missing-14745` is defined nowhere, and nothing
//! calls AWS.

use std::path::{Path, PathBuf};

use trusty_code::task::mock_llm::MOCK_LLM_ENV;

use super::instance;
use crate::ask::declared_aws::{DeclaredAws, declared_aws_in, production_client_in};
use crate::assistants::AssistantHome;
use crate::channels::credentials::test_env::EnvVarGuard;

/// An agent config for `izzie` declaring `aws_profile = "missing-14745"`.
const DECLARING: &str = r#"[agent]
name = "izzie"
role = "assistant"
model = "bedrock/us.anthropic.claude-sonnet-4-6"
description = "test assistant"

[llm]
temperature = 0.0
max_tokens = 1024
aws_profile = "missing-14745"
aws_region = "us-west-2"

[system_prompt]
content = "You are Izzie."
"#;

/// A temporary agent directory, created.
fn agents_dir(tmp: &tempfile::TempDir) -> PathBuf {
    let dir = tmp.path().join("agents");
    std::fs::create_dir_all(&dir).expect("agent dir");
    dir
}

/// Point `home`'s `[ask] model` at `model`.
fn ask_model(home: &AssistantHome, model: &str) {
    std::fs::write(
        home.config_path(),
        format!("id = \"izzie\"\n\n[ask]\nmodel = \"{model}\"\n"),
    )
    .expect("write config.toml");
}

fn write(path: &Path, body: &str) {
    std::fs::write(path, body).expect("write agent config");
}

/// Why: review item 3 — a `<id>/` package that does not load (here, no
/// `persona.md`) is an error, never "no profile declared"; a flat config
/// declares its values; no file at all declares nothing.
/// Test: itself.
#[test]
fn an_agent_package_that_does_not_load_is_an_error() {
    let tmp = tempfile::tempdir().expect("temp");
    let home = instance(&tmp);
    let dir = agents_dir(&tmp);

    assert_eq!(
        declared_aws_in(std::slice::from_ref(&dir), &home).expect("no config"),
        DeclaredAws::default()
    );

    write(&dir.join("izzie.toml"), DECLARING);
    let flat = declared_aws_in(std::slice::from_ref(&dir), &home).expect("a flat config loads");
    assert_eq!(flat.profile.as_deref(), Some("missing-14745"));
    assert_eq!(flat.region.as_deref(), Some("us-west-2"));
    assert_eq!(flat.source, Some(dir.join("izzie.toml")));

    let package = dir.join("izzie");
    std::fs::create_dir_all(&package).expect("package dir");
    write(&package.join("agent.toml"), DECLARING);
    let err = declared_aws_in(&[dir], &home).expect_err("a package without persona.md");
    assert!(err.to_string().contains("does not load"), "{err}");
}

/// Why: review item 4 — a declared profile gates only an assistant whose
/// `[ask]` model routes to Bedrock; OpenRouter and Lemonade asks build.
/// Test: itself.
#[test]
#[serial_test::serial]
fn a_declared_profile_gates_only_a_bedrock_ask() {
    let _live = EnvVarGuard::set(MOCK_LLM_ENV, "");
    let tmp = tempfile::tempdir().expect("temp");
    // Absent AWS files: no profile is defined, and no real AWS file is read.
    let aws = tmp.path().join("aws");
    let _config = EnvVarGuard::set("AWS_CONFIG_FILE", aws.join("config").to_str().unwrap());
    let _creds = EnvVarGuard::set(
        "AWS_SHARED_CREDENTIALS_FILE",
        aws.join("credentials").to_str().unwrap(),
    );
    let home = instance(&tmp);
    let dir = agents_dir(&tmp);
    write(&dir.join("izzie.toml"), DECLARING);

    for model in ["anthropic/claude-sonnet-4-6", "lemonade/qwen3"] {
        ask_model(&home, model);
        assert!(
            production_client_in(std::slice::from_ref(&dir), &home).is_ok(),
            "a {model} ask must not be refused for the AWS profile"
        );
    }

    ask_model(&home, "bedrock/us.anthropic.claude-sonnet-4-6");
    let Err(err) = production_client_in(&[dir], &home) else {
        panic!("a Bedrock ask on an undefined profile was built");
    };
    assert!(err.to_string().contains("'missing-14745'"), "{err}");
}
