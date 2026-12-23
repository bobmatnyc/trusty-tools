//! The cleanup sweep's `gh` identity, through the production source (#12409).
//!
//! Why: the sweep tests drive scripted fakes, so they never saw the daemon's
//! sweep run `gh` with launchd's bare environment and exit 4 every tick.
//! What: [`BoundGh`] over the PR watch's resolver and a temp registry, with a
//! stub `gh` first on `PATH` that exits 4 unless `GH_TOKEN` or `GH_CONFIG_DIR`
//! is set, inside a credential sandbox with `GH_CONFIG_DIR` removed.
//! Test: the tests below.

use std::path::{Path, PathBuf};

use chrono::Utc;
use tempfile::TempDir;
use trusty_common::credentials::test_sandbox::CredentialSandbox;

use super::{BoundGh, run_sweep_with};
use crate::core::pr_cleanup::auth_backoff::AuthBackoff;
use crate::core::pr_cleanup::{CleanupRegistry, CleanupScope, OpenedPr};
use crate::daemon::services::pr_watch_ports::daemon_identity;
use crate::session_manager::SessionManager;

const REPO: &str = "acme-labs/jev-matching";
const ORIGIN: &str = "https://github.com/acme-labs/jev-matching";

/// A stub `gh`: exit 4 unless an identity is bound; logs `GH_CONFIG_DIR` and
/// argv per call; answers every `pr view` with an OPEN pull request.
const STUB: &str = r#"#!/bin/sh
echo "dir=$GH_CONFIG_DIR $*" >> "$(dirname "$0")/calls.log"
if [ -z "$GH_TOKEN" ] && [ -z "$GH_CONFIG_DIR" ]; then
  echo "To get started with GitHub CLI, please run:  gh auth login" >&2
  exit 4
fi
echo '{"state":"OPEN","headRefName":"feat/x","headRefOid":"abc123","baseRefName":"main"}'
"#;

/// Launchd's environment, a stub `gh`, a project registry and a cleanup
/// registry holding one pending PR for [`REPO`].
struct Launchd {
    sandbox: CredentialSandbox,
    bin: PathBuf,
    registry: PathBuf,
    cleanup: CleanupRegistry,
}

impl Launchd {
    /// Caller is `#[serial]` and holds the PATH lock.
    fn enter() -> Self {
        let mut sandbox = CredentialSandbox::enter();
        sandbox.remove("GH_CONFIG_DIR");
        let bin = sandbox.root().join("bin");
        std::fs::create_dir_all(&bin).expect("bin dir");
        trusty_common::exec_stub::write_executable(&bin.join("gh"), STUB).expect("stub gh");
        let mut path = vec![bin.clone()];
        path.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        sandbox.set("PATH", std::env::join_paths(path).expect("join PATH"));
        let registry = sandbox.root().join("registry");
        std::fs::create_dir_all(&registry).expect("registry dir");
        let cleanup = CleanupRegistry::at(sandbox.root().join("pr-cleanup.json"));
        cleanup
            .record_open(OpenedPr {
                pr: 7,
                repo: REPO.into(),
                repo_root: sandbox.root().to_path_buf(),
                opened_at: Utc::now(),
                cleaned_at: None,
                scope: CleanupScope::Wide,
            })
            .expect("record the pending PR");
        Self {
            sandbox,
            bin,
            registry,
            cleanup,
        }
    }

    fn registry(&self, body: &str) {
        std::fs::write(self.registry.join("projects.json"), body).expect("projects.json");
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.bin.join("calls.log")).unwrap_or_default()
    }

    /// Run `ticks` production sweeps over one gate; the count each cleaned.
    fn sweep(&self, ticks: usize, backoff: &AuthBackoff) -> Vec<usize> {
        let ghs = BoundGh::new(daemon_identity(self.registry.clone()));
        let dir = TempDir::new().expect("tempdir");
        // A sync test: the PATH lock is a std guard, never held across an await.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async {
            let mgr =
                SessionManager::new(dir.path(), crate::runtime::test_helpers::FakeTmux::new())
                    .await
                    .expect("session manager");
            let mut out = Vec::new();
            for _ in 0..ticks {
                out.push(run_sweep_with(&mgr, &ghs, &self.cleanup, backoff).await);
            }
            out
        })
    }
}

/// A registry pinning [`ORIGIN`] to the gh config dir `dir`.
fn pin_body(dir: &Path) -> String {
    format!(
        r#"{{"projects":{{"jev-matching":{{"name":"jev-matching","repo_url":"{ORIGIN}","default_branch":"main","gh_account":"acme-admin","github":{{"config_dir":"{}"}}}}}}}}"#,
        dir.display()
    )
}

/// 🔴 #12409 REGRESSION: a repo pinned in the registry is swept through that
/// identity under launchd's environment — `gh` runs with the pinned
/// `GH_CONFIG_DIR` and answers, so no auth strike is recorded.
#[test]
#[serial_test::serial]
fn a_pinned_repo_sweeps_through_its_bound_identity() {
    let _path = crate::test_support::lock_path_env();
    let env = Launchd::enter();
    let gh_dir = env.sandbox.root().join("gh-acme");
    std::fs::create_dir_all(&gh_dir).expect("gh dir");
    std::fs::write(
        gh_dir.join("hosts.yml"),
        "github.com:\n    git_protocol: https\n    user: acme-admin\n",
    )
    .expect("hosts.yml");
    env.registry(&pin_body(&gh_dir));
    let backoff = AuthBackoff::new();
    assert_eq!(
        env.sweep(2, &backoff),
        vec![0, 0],
        "an OPEN PR is not cleaned"
    );
    let calls = env.calls();
    let want = format!("dir={} pr view 7 --repo {REPO}", gh_dir.display());
    // #12409: the OPEN PR is read once; tick two's back-off holds.
    assert_eq!(calls.lines().count(), 1, "one read: {calls}");
    assert!(
        calls.lines().all(|l| l.starts_with(&want)),
        "gh must run under the pinned config dir; want {want:?}, got:\n{calls}"
    );
    assert_eq!(backoff.degraded_reason(), None, "no auth failure");
    assert_eq!(env.cleanup.pending().len(), 1, "the OPEN PR stays pending");
}

/// 🔴 #12409 FAIL-CLOSED: with no identity — nothing pinned, or a registry
/// that cannot answer — the sweep spawns no `gh` on any tick, stamps nothing,
/// and records no auth failure. Once-per-start logging is
/// `an_unbound_repo_is_reported_once_per_reason`.
#[test]
#[serial_test::serial]
fn an_unbound_repo_is_swept_with_no_gh() {
    let _path = crate::test_support::lock_path_env();
    for body in [r#"{"projects":{}}"#, "{}"] {
        let env = Launchd::enter();
        env.registry(body);
        let backoff = AuthBackoff::new();
        assert_eq!(env.sweep(3, &backoff), vec![0, 0, 0], "registry {body}");
        assert_eq!(env.calls(), "", "no gh may run unbound (registry {body})");
        assert_eq!(env.cleanup.pending().len(), 1, "nothing is stamped");
        assert_eq!(
            backoff.degraded_reason(),
            None,
            "no identity is not an auth failure"
        );
    }
}
