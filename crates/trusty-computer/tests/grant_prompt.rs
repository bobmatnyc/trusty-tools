//! The `grant` prompt as the operator sees it, on a real terminal (#12942).
//!
//! The dialog shows the one-time code and closes on Allow; the CLI prompt
//! comes after. These tests run the real CLI on a pty against the rig's
//! broker (fake dialog): the prompt names the grant dialog and the way to
//! recover, the code is never printed or echoed, and a blank or expired
//! entry ends the command at once with a non-zero exit.

mod common;

use common::pty::{TtyCli, has_token};
use common::rig::{BUNDLE, Rig, pid};

/// `trusty-computer grant` for the rig's app, on a pty.
fn grant_on_tty(rig: &Rig) -> TtyCli {
    let pid = pid().to_string();
    TtyCli::spawn(
        &rig.state(),
        &["grant", BUNDLE, "--pid", &pid, "--window", "1"],
    )
}

fn confirms(rig: &Rig) -> usize {
    rig.audit()
        .iter()
        .filter(|l| l["op"] == "grant_confirm")
        .count()
}

#[test]
fn prompt_names_the_grant_dialog_and_hides_the_code() {
    let rig = Rig::new();
    let mut cli = grant_on_tty(&rig);
    let prompt = cli.wait_for_prompt();
    assert!(prompt.contains("grant dialog"), "{prompt:?}");
    assert!(
        prompt.contains("re-run `trusty-computer grant`"),
        "{prompt:?}"
    );
    let code = rig.dialog.last_code();
    assert!(!has_token(&prompt, &code), "the prompt shows no code");
    cli.type_line(&code);
    let (out, screen) = cli.finish();
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(stdout.contains("\"code\":\"tc-"), "{stdout}");
    // The CLI prints the code nowhere, and the terminal does not echo it.
    assert!(!has_token(&stdout, &code), "stdout: {stdout}");
    assert!(!has_token(&stderr, &code), "stderr: {stderr}");
    assert!(!has_token(&screen, &code), "terminal: {screen:?}");
}

#[test]
fn blank_code_exits_at_once_with_the_recovery_step() {
    let rig = Rig::new();
    let before = confirms(&rig);
    let mut cli = grant_on_tty(&rig);
    cli.wait_for_prompt();
    cli.type_line("");
    let (out, _) = cli.finish();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("no_code"), "{stderr}");
    assert!(
        stderr.contains("re-run `trusty-computer grant`"),
        "{stderr}"
    );
    assert_eq!(confirms(&rig), before, "a blank entry sends no confirm");
}

#[test]
fn expired_code_says_so_and_exits_nonzero() {
    let rig = Rig::new();
    let mut cli = grant_on_tty(&rig);
    cli.wait_for_prompt();
    rig.advance(121.0);
    cli.type_line(&rig.dialog.last_code());
    let (out, _) = cli.finish();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("code_expired"), "{stderr}");
    assert!(
        stderr.contains("re-run `trusty-computer grant`"),
        "{stderr}"
    );
}
