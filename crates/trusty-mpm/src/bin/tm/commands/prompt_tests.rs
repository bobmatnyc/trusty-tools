//! Tests for `tm prompt` arguments, prompt source and argv (#9879).

use clap::Parser as _;

use super::*;
use crate::cli::{Cli, Command};

fn parse(args: &[&str]) -> PromptArgs {
    let mut argv = vec!["tm", "prompt"];
    argv.extend_from_slice(args);
    match Cli::try_parse_from(argv).expect("parse").command {
        Some(Command::Prompt(a)) => a,
        other => panic!("not a prompt command: {other:?}"),
    }
}

#[test]
fn cli_parses_prompt_with_text() {
    let a = parse(&["/work/p", "say hi", "--json", "--timeout-secs", "5"]);
    assert_eq!(a.project, "/work/p");
    assert_eq!(a.prompt.as_deref(), Some("say hi"));
    assert!(a.json);
    assert_eq!(a.timeout_secs, 5);
}

#[test]
fn cli_parses_prompt_defaults() {
    let a = parse(&["/work/p"]);
    assert_eq!(a.prompt, None);
    assert!(!a.json);
    assert_eq!(a.timeout_secs, DEFAULT_TIMEOUT_SECS);
    assert_eq!(parse(&["/work/p", "-"]).prompt.as_deref(), Some("-"));
}

#[test]
fn prompt_comes_from_the_argument() {
    let stdin = std::io::Cursor::new("ignored");
    assert_eq!(read_prompt(Some("hello"), stdin).expect("prompt"), "hello");
}

#[test]
fn prompt_dash_or_none_reads_stdin() {
    for arg in [Some("-"), None] {
        let stdin = std::io::Cursor::new("from stdin\n");
        assert_eq!(read_prompt(arg, stdin).expect("prompt"), "from stdin\n");
    }
}

#[test]
fn an_empty_prompt_is_refused() {
    assert!(read_prompt(Some("  "), std::io::Cursor::new("")).is_err());
    assert!(read_prompt(None, std::io::Cursor::new("\n\t")).is_err());
}

#[test]
fn headless_command_appends_print_mode_flags() {
    let spec = trusty_mpm::runtime::launch_spec::LaunchSpec {
        session_id: String::new(),
        launch_id: String::new(),
        cwd: "/work/p".into(),
        program: "claude".into(),
        args: vec!["--append-system-prompt-file".into(), "/tmp/pm.txt".into()],
        env_unset: vec!["ANTHROPIC_API_KEY".into()],
        env_set: Vec::new(),
    };
    let cmd = headless_command(&spec);
    let args: Vec<_> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        args,
        [
            "--append-system-prompt-file",
            "/tmp/pm.txt",
            "-p",
            "--output-format",
            "stream-json",
            "--verbose"
        ]
    );
    assert!(
        cmd.get_envs()
            .any(|(k, v)| k == "ANTHROPIC_API_KEY" && v.is_none()),
        "the metered key stays removed"
    );
}
