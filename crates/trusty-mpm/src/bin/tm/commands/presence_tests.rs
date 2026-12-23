//! Tests for `tm presence local` (`presence.rs`), #8878 PR2a. A fake
//! authenticator stands in for Touch ID; every refusal asserts no
//! `.presence` was written.

use std::cell::Cell;

use trusty_mpm::core::presence::grant_path;
use trusty_mpm::core::presence_local::{Authenticator, PresenceOutcome};

use super::*;
use crate::commands::pm_guard_trust_anchor::tests::{
    ARCHITECT, allowlist, architect_table, bound_env, fixture, pm_env, spoof_env, table,
};

/// A fake authenticator: answers `outcome` and counts its prompts.
pub(crate) struct Fake {
    pub(crate) outcome: PresenceOutcome,
    pub(crate) prompts: Cell<usize>,
}

impl Fake {
    pub(crate) fn new(outcome: PresenceOutcome) -> Self {
        Self {
            outcome,
            prompts: Cell::new(0),
        }
    }
}

impl Authenticator for Fake {
    fn authenticate(&self, _reason: &str) -> PresenceOutcome {
        self.prompts.set(self.prompts.get() + 1);
        self.outcome.clone()
    }
}

fn source(root: &Path) -> KeySource {
    KeySource::for_root(root, true)
}

/// Spoof: a PM (and an unbound or subagent caller) gets no prompt and no grant.
#[test]
fn a_pm_calling_presence_local_is_refused_before_any_prompt_8878() {
    let fx = fixture();
    let root = fx.home.join(ANCHOR_ROOT);
    let fake = Fake::new(PresenceOutcome::Granted);
    let subagent = HookEnv {
        sub_agent: true,
        ..bound_env(&fx)
    };
    for env in [pm_env(&fx), spoof_env(&fx), subagent] {
        let err =
            local(&env, || allowlist(&fx), &fake, &source(&root), &root).expect_err("refused");
        assert!(err.to_string().contains("presence unavailable"), "{err}");
    }
    assert_eq!(fake.prompts.get(), 0, "no prompt was shown");
    assert!(
        !grant_path(&root, ARCHITECT.pid).exists(),
        "no grant was written"
    );
}

#[test]
fn a_declined_or_unavailable_prompt_writes_no_grant_8878() {
    let fx = fixture();
    let root = fx.home.join(ANCHOR_ROOT);
    for outcome in [
        PresenceOutcome::Declined("cancelled".into()),
        PresenceOutcome::Unavailable("no GUI session".into()),
    ] {
        let fake = Fake::new(outcome);
        let env = bound_env(&fx);
        assert!(local(&env, || allowlist(&fx), &fake, &source(&root), &root).is_err());
        assert_eq!(fake.prompts.get(), 1);
        assert!(!grant_path(&root, ARCHITECT.pid).exists());
    }
}

/// Happy path: the bound Architect, a granted prompt, a grant the gate accepts.
#[test]
fn presence_local_grants_the_bound_architect_8878() {
    let fx = fixture();
    let root = fx.home.join(ANCHOR_ROOT);
    let fake = Fake::new(PresenceOutcome::Granted);
    let path = local(
        &bound_env(&fx),
        || allowlist(&fx),
        &fake,
        &source(&root),
        &root,
    )
    .expect("granted");
    assert_eq!(path, grant_path(&root, ARCHITECT.pid));
    let key = source(&root)
        .load()
        .expect("key")
        .expect("made on first use");
    let now = presence::unix_secs(std::time::SystemTime::now());
    assert!(presence::check(&root, &ARCHITECT, || Some(key), now).is_ok());
}

/// #13682: the `!` and Bash-tool shells carry no `CLAUDE_PROJECT_DIR`. The
/// recorded Architect is the project, every check runs, and the bound
/// Architect is granted. Unset and empty both resolve.
#[test]
fn presence_local_without_claude_project_dir_resolves_the_bound_project_13682() {
    for project_dir in [None, Some(std::ffi::OsString::new())] {
        let fx = fixture();
        let root = fx.home.join(ANCHOR_ROOT);
        let fake = Fake::new(PresenceOutcome::Granted);
        let env = HookEnv {
            project_dir,
            ..bound_env(&fx)
        };
        let path = local(&env, || allowlist(&fx), &fake, &source(&root), &root)
            .expect("granted without CLAUDE_PROJECT_DIR");
        assert_eq!(path, grant_path(&root, ARCHITECT.pid));
        assert_eq!(fake.prompts.get(), 1);
    }
}

/// #13682: with `CLAUDE_PROJECT_DIR` unset, a session with no launch record,
/// or no recorded Architect to resolve, is refused before any prompt.
#[test]
fn presence_local_without_claude_project_dir_refuses_an_unbound_session_13682() {
    let fx = fixture();
    let root = fx.home.join(ANCHOR_ROOT);
    let fake = Fake::new(PresenceOutcome::Granted);
    // Every check passes but the launch record, which was never written.
    let unrecorded = HookEnv {
        claude: table(architect_table()),
        project_dir: None,
        ..spoof_env(&fx)
    };
    let err = local(&unrecorded, || allowlist(&fx), &fake, &source(&root), &root)
        .expect_err("no launch record");
    let text = err.to_string();
    assert!(text.contains("presence unavailable"), "{text}");
    assert!(text.contains("no Architect launch record"), "{text}");
    // The launch record exists, but no Architect is recorded in the config.
    let env = HookEnv {
        project_dir: None,
        ..bound_env(&fx)
    };
    let err = local(&env, MpmConfig::default, &fake, &source(&root), &root)
        .expect_err("no recorded Architect");
    let text = err.to_string();
    assert!(text.contains("presence unavailable"), "{text}");
    assert!(
        text.contains("CLAUDE_PROJECT_DIR=<architect dir> tm presence local"),
        "{text}"
    );
    assert_eq!(fake.prompts.get(), 0, "no prompt was shown");
    assert!(!grant_path(&root, ARCHITECT.pid).exists());
}

/// #13682: a set `CLAUDE_PROJECT_DIR` must still agree with the launch
/// record, even when it names another allow-listed Architect directory.
#[test]
fn presence_local_refuses_a_claude_project_dir_that_disagrees_with_the_binding_13682() {
    let fx = fixture();
    let root = fx.home.join(ANCHOR_ROOT);
    let fake = Fake::new(PresenceOutcome::Granted);
    let other = fx.home.join("other-architect");
    std::fs::create_dir_all(&other).expect("mkdir other");
    std::fs::write(other.join(".trusty-mpm.toml"), "profile = \"supervisor\"\n")
        .expect("write other profile");
    let config = || {
        let mut config = allowlist(&fx);
        if let Some(architect) = config.architect.as_mut() {
            architect.projects.push(other.clone());
        }
        config
    };
    let env = HookEnv {
        project_dir: Some(other.clone().into_os_string()),
        ..bound_env(&fx)
    };
    let err = local(&env, config, &fake, &source(&root), &root).expect_err("other project");
    let text = err.to_string();
    assert!(text.contains("another project directory"), "{text}");
    assert_eq!(fake.prompts.get(), 0, "no prompt was shown");
    assert!(!grant_path(&root, ARCHITECT.pid).exists());
}
