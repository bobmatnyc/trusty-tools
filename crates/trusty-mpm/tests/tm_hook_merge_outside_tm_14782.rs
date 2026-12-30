//! #14782: a merge outside `tm pr merge` is refused in trusty-tools, with
//! `[pm_guard] enabled` on and off, for the main session and a subagent.
//!
//! Why: owner ruling 2026-12-30 — PRs reach `main` in tested batches, and the
//! refusal covers the direct `gh pr merge` path too. The hosts run with
//! `[pm_guard] enabled = false`, so the rule lives in `tm hook --egress-guard`,
//! the hook that stays registered. Ruling 8 (Architect 14:26Z): trusty-tools
//! only, so a project whose `origin` is another repository is not gated.
//! What: every case is TEXT handed to a hook as its stdin payload; nothing
//! runs `gh` or reaches GitHub. The project is a local `git init` whose
//! `origin` URL names the repository; no remote is fetched.
//! Test: `cargo test -p trusty-mpm --test integration tm_hook_merge_outside_tm_14782::`.

use crate::common;

use std::io::Write;
use std::path::PathBuf;
use std::process::Stdio;

/// The main session, and a subagent.
const CALLERS: [bool; 2] = [false, true];

/// The policy id the deny names.
const POLICY: &str = "GP-058";

/// A temp folder holding the hook's home and a project with an `origin`.
struct Host {
    _dir: tempfile::TempDir,
    root: PathBuf,
    on: bool,
}

impl Host {
    /// A host with `[pm_guard] enabled = on` and a project whose `origin` is
    /// `https://github.com/<slug>.git`.
    fn new(on: bool, slug: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canonical tempdir");
        for sub in ["home/.trusty-mpm", "project"] {
            std::fs::create_dir_all(root.join(sub)).expect("mkdir");
        }
        std::fs::write(
            root.join("home/.trusty-mpm/config.toml"),
            format!("[pm_guard]\nenabled = {on}\n"),
        )
        .expect("write config");
        common::write_disk_threshold(&root.join("home"), 100);
        let project = root.join("project");
        let url = format!("https://github.com/{slug}.git");
        for args in [
            vec!["init", "-q"],
            vec!["remote", "add", "origin", url.as_str()],
        ] {
            let status = std::process::Command::new("git")
                .args(&args)
                .current_dir(&project)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .status()
                .expect("run git");
            assert!(status.success(), "git {args:?}");
        }
        Self {
            _dir: dir,
            root,
            on,
        }
    }

    /// The stdout of `tm hook <mode>` for a Bash call of `command`.
    fn hook(&self, mode: &str, command: &str, subagent: bool) -> String {
        let project = self.root.join("project");
        let mut cmd = common::tm_command_in(&self.root.join("home"));
        cmd.args(["--url", "http://127.0.0.1:1", "hook", mode])
            .current_dir(&project)
            .env("TRUSTY_DATA_DIR_OVERRIDE", self.root.join("data"))
            .env("CLAUDE_PROJECT_DIR", &project)
            .env("TRUSTY_MPM_SESSION_PROFILE", "pm");
        for name in [
            "TRUSTY_MPM_ALLOW_HOST_STATE",
            "TRUSTY_MPM_DISABLE_HOOKS",
            "CLAUDE_MPM_SUB_AGENT",
            "TRUSTY_MPM_PM_UNRESTRICTED",
            "TRUSTY_MPM_PM_DENY_BY_DEFAULT",
            "GIT_DIR",
            "GIT_WORK_TREE",
        ] {
            cmd.env_remove(name);
        }
        let mut payload = serde_json::json!({
            "hook_event_name": "PreToolUse",
            "session_id": "s-14782",
            "cwd": project.display().to_string(),
            "tool_name": "Bash",
            "tool_input": { "command": command },
        });
        if subagent {
            payload["agent_id"] = serde_json::json!("a-14782");
            payload["agent_type"] = serde_json::json!("version-control");
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn tm hook");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(payload.to_string().as_bytes())
            .expect("write stdin");
        let out = child.wait_with_output().expect("wait");
        assert!(out.status.success(), "a hook exits 0: {out:?}");
        String::from_utf8(out.stdout).expect("utf-8 stdout")
    }

    /// The refusals the registered hooks print for one call.
    fn refusals(&self, command: &str, subagent: bool) -> Vec<String> {
        let modes: &[&str] = if self.on {
            &["--pm-guard", "--egress-guard"]
        } else {
            &["--egress-guard"]
        };
        modes
            .iter()
            .map(|mode| self.hook(mode, command, subagent))
            .filter(|out| out.contains("\"deny\""))
            .collect()
    }

    /// Whether this rule refused `command`, for each caller.
    fn by_rule(&self, command: &str) -> [bool; 2] {
        CALLERS.map(|subagent| {
            self.refusals(command, subagent)
                .iter()
                .any(|out| out.contains(POLICY))
        })
    }
}

/// The merges the rule refuses in trusty-tools.
const MERGES: &[&str] = &[
    "gh pr merge 42 --squash",
    "gh pr merge 42 --squash --auto",
    "gh api -X PUT repos/bobmatnyc/trusty-tools/pulls/42/merge -f merge_method=squash",
    "bash -c 'gh pr merge 42'",
];

/// Calls the rule lets through.
const ALLOWED: &[&str] = &[
    "gh pr merge 42 --disable-auto",
    "gh pr view 42",
    "tm pr merge 42",
];

/// FAILS BEFORE #14782: with pm-guard off nothing refused a raw merge.
#[test]
fn a_raw_merge_is_refused_in_trusty_tools_with_pm_guard_on_and_off() {
    for on in [false, true] {
        let host = Host::new(on, "bobmatnyc/trusty-tools");
        for command in MERGES {
            assert_eq!(host.by_rule(command), [true, true], "on={on} {command}");
        }
        for command in ALLOWED {
            assert_eq!(host.by_rule(command), [false, false], "on={on} {command}");
        }
    }
}

/// Ruling 8: a project whose `origin` is another repository is not gated.
#[test]
fn a_raw_merge_in_another_repository_is_not_gated() {
    for on in [false, true] {
        let host = Host::new(on, "someone/else");
        for command in MERGES.iter().take(2) {
            assert_eq!(host.by_rule(command), [false, false], "on={on} {command}");
        }
        let named = "gh pr merge 42 -R bobmatnyc/trusty-tools";
        assert_eq!(host.by_rule(named), [true, true], "on={on} {named}");
    }
}
