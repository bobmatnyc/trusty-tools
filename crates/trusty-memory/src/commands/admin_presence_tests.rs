//! Tests for the operator-presence check (#14843, refs #14699).

use std::cell::{Cell, RefCell};

use clap::Parser;
use trusty_common::presence_local::{Authenticator, PresenceOutcome};

use super::{PresenceRefused, presence_prompt, run_present};
use crate::commands::admin_cli::{AdminCli, AdminCommand};

/// A fixed answer that records every prompt it was shown.
struct FakeAuth {
    outcome: PresenceOutcome,
    prompts: RefCell<Vec<String>>,
}

impl FakeAuth {
    fn new(outcome: PresenceOutcome) -> Self {
        Self {
            outcome,
            prompts: RefCell::new(Vec::new()),
        }
    }
}

impl Authenticator for FakeAuth {
    fn authenticate(&self, reason: &str) -> PresenceOutcome {
        self.prompts.borrow_mut().push(reason.to_owned());
        self.outcome.clone()
    }
}

fn parse(args: &[&str]) -> AdminCommand {
    let argv = std::iter::once("trusty-memory-admin").chain(args.iter().copied());
    AdminCli::try_parse_from(argv).expect("parses").command
}

/// Run `palace backup p` under `auth`; returns the result and whether the
/// verb ran.
async fn backup_under(auth: &dyn Authenticator) -> (anyhow::Result<()>, bool) {
    let ran = Cell::new(false);
    let result = run_present(parse(&["palace", "backup", "p"]), auth, |_| async {
        ran.set(true);
        Ok(())
    })
    .await;
    (result, ran.get())
}

/// The refusal inside `result`, which must be a [`PresenceRefused`].
fn refusal(result: anyhow::Result<()>) -> PresenceRefused {
    let err = result.expect_err("refused");
    err.downcast_ref::<PresenceRefused>()
        .cloned()
        .unwrap_or_else(|| panic!("not a presence refusal: {err:?}"))
}

/// Why: #14843 — a granted check runs the verb, once.
/// Test: itself.
#[tokio::test]
async fn granted_presence_runs_the_verb() {
    let auth = FakeAuth::new(PresenceOutcome::Granted);
    let (result, ran) = backup_under(&auth).await;
    assert!(result.is_ok(), "{result:?}");
    assert!(ran, "the verb ran");
    assert_eq!(auth.prompts.borrow().len(), 1);
}

/// Why: #14843 — a cancelled, failed or timed-out prompt refuses, and the
/// verb never runs, so no store opens and no file is written.
/// Test: itself.
#[tokio::test]
async fn declined_presence_refuses_and_runs_nothing() {
    let auth = FakeAuth::new(PresenceOutcome::Declined("cancelled".into()));
    let (result, ran) = backup_under(&auth).await;
    assert!(!ran, "the verb must not run");
    let refused = refusal(result);
    assert_eq!(refused.0, "declined: cancelled");
    assert!(
        refused
            .to_string()
            .contains("Nothing was opened or written")
    );
}

/// Why: #14843 — no prompt can reach a person (SSH, no GUI session): refuse.
/// Test: itself.
#[tokio::test]
async fn unavailable_presence_refuses_and_runs_nothing() {
    let auth = FakeAuth::new(PresenceOutcome::Unavailable("over SSH".into()));
    let (result, ran) = backup_under(&auth).await;
    assert!(!ran, "the verb must not run");
    assert_eq!(refusal(result).0, "unavailable: over SSH");
}

/// Why: #14843 — off macOS the production authenticator has no prompt, so
/// the admin binary refuses every verb there. Runs on the Linux build host.
/// Test: itself.
#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn off_macos_the_local_authenticator_refuses() {
    let auth = trusty_common::presence_local::LocalAuthenticator;
    let (result, ran) = backup_under(&auth).await;
    assert!(!ran, "the verb must not run");
    assert!(refusal(result).0.starts_with("unavailable: "));
}

/// Why: #14843 — the person approving sees the exact verb and arguments.
/// Test: itself.
#[tokio::test]
async fn the_prompt_names_the_verb_and_its_arguments() {
    let command = parse(&["palace", "backup", "my-palace", "--dest", "snap-1"]);
    let prompt = presence_prompt(&command);
    for part in [
        "trusty-memory-admin palace",
        "Backup",
        "my-palace",
        "snap-1",
    ] {
        assert!(prompt.contains(part), "{part} not in {prompt}");
    }
    let auth = FakeAuth::new(PresenceOutcome::Granted);
    run_present(command, &auth, |_| async { Ok(()) })
        .await
        .expect("granted");
    assert_eq!(*auth.prompts.borrow(), [prompt]);
    let doctor = presence_prompt(&parse(&["doctor"]));
    assert_eq!(doctor, "run trusty-memory-admin doctor with Doctor");
}
