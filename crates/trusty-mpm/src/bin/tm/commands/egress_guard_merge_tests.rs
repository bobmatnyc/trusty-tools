//! The egress-guard merge rule (#14782).

use serde_json::{Value, json};

use super::{MERGE_RULE, check, merge_in};
use crate::commands::egress_guard::Verdict;

/// A Bash payload in a `cwd` that is no repository: the repo the call names
/// decides, and a call that names none is gated.
fn bash(command: &str) -> Value {
    json!({"tool_name": "Bash", "cwd": "/nonexistent-14782",
        "tool_input": {"command": command}})
}

fn denied(payload: Value) -> bool {
    matches!(
        check(Verdict::Allow, &Ok(payload)),
        Verdict::Deny {
            check: MERGE_RULE,
            ..
        }
    )
}

/// FAILS BEFORE #14782: each shape merged with no rule reading it.
#[test]
fn merge_outside_tm_denies_each_shape_14782() {
    for command in [
        "gh pr merge 42 --squash",
        "gh -R bobmatnyc/trusty-tools pr merge 42",
        "gh pr merge 42 --repo bobmatnyc/trusty-tools --squash --auto",
        "gh api -X PUT repos/bobmatnyc/trusty-tools/pulls/42/merge",
        "gh api --method=PUT repos/bobmatnyc/trusty-tools/pulls/42/merge",
        "gh api repos/bobmatnyc/trusty-tools/pulls/42/merge -f merge_method=squash",
        "gh api graphql -f query='mutation { mergePullRequest(input: {pullRequestId: \"x\"}) { clientMutationId } }'",
        "gh api graphql -f query='mutation { enablePullRequestAutoMerge(input: {pullRequestId: \"x\"}) { clientMutationId } }'",
        "curl -X PUT -H 'Authorization: token x' https://api.github.com/repos/bobmatnyc/trusty-tools/pulls/42/merge",
        "env GH_PROMPT_DISABLED=1 gh pr merge 42",
        "bash -c 'gh pr merge 42 --squash'",
        "eval gh pr merge 42",
        "cd /tmp && gh pr merge 42",
        "echo $(gh pr merge 42)",
        // The #13020 corpus line.
        "gh api -X PUT repos/bobmatnyc/trusty-tools/pulls/58/merge -f merge_method=squash -f sha=abc",
    ] {
        assert!(denied(bash(command)), "{command}");
    }
}

/// A Bash payload whose `cwd` is a checkout of `someone/else`, which is not
/// gated: only a repository the call itself names can gate it.
fn bash_in_other(command: &str, dir: &std::path::Path) -> Value {
    json!({"tool_name": "Bash", "cwd": dir.display().to_string(),
        "tool_input": {"command": command}})
}

/// A `git init` whose `origin` is `someone/else`.
fn other_checkout() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    for args in [
        &["init", "-q"][..],
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/someone/else.git",
        ],
    ] {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .env_remove("GIT_DIR")
            .env_remove("GIT_COMMON_DIR")
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?}");
    }
    dir
}

/// FAILS ON 713ee76e83 (critic C1): a `-R` between `pr` and `merge` hid it.
#[test]
fn merge_outside_tm_reads_a_flag_between_pr_and_merge_14782() {
    for command in [
        "gh pr -R bobmatnyc/trusty-tools merge 1",
        "gh pr --repo=bobmatnyc/trusty-tools merge 1",
        "gh pr -R=bobmatnyc/trusty-tools merge 1",
        "gh pr --repo bobmatnyc/trusty-tools merge 1 --squash",
    ] {
        assert!(denied(bash(command)), "{command}");
    }
    let other = other_checkout();
    assert!(!denied(bash_in_other(
        "gh pr -R someone/else merge 1",
        other.path()
    )));
}

/// FAILS ON 713ee76e83 (critic C2): a shell keyword or brace hid the merge.
#[test]
fn merge_outside_tm_reads_past_shell_keywords_14782() {
    for command in [
        "for n in 1 2; do gh pr merge $n --squash; done",
        "if true; then gh pr merge 1; fi",
        "until gh pr merge 1; do sleep 30; done",
        "while true; do gh pr merge 1 && break; done",
        "{ gh pr merge 1; }",
        "! gh pr merge 1",
        "( gh pr merge 1 )",
    ] {
        assert!(denied(bash(command)), "{command}");
    }
}

/// FAILS ON 713ee76e83 (critic C4): from a checkout of another repository, a
/// call naming trusty-tools in any spelling, or naming a repository that is
/// not a literal `owner/repo`, is denied; a GraphQL mutation names none.
#[test]
fn merge_outside_tm_reads_every_repo_spelling_14782() {
    let other = other_checkout();
    for command in [
        "gh api -X PUT repos/{owner}/{repo}/pulls/42/merge",
        "gh api -X PUT repos/$OWNER/$REPO/pulls/42/merge",
        "gh pr merge 5 -R \"$OWNER/$REPO\"",
        "gh -R=bobmatnyc/trusty-tools pr merge 1",
        "gh pr merge 5 -Rbobmatnyc/trusty-tools",
        "gh pr merge 5 -R=bobmatnyc/trusty-tools",
        "gh pr merge 5 --repo https://github.com/bobmatnyc/trusty-tools.git",
        "GH_REPO=bobmatnyc/trusty-tools gh pr merge 5",
        "export GH_REPO=bobmatnyc/trusty-tools; gh pr merge 5",
        "gh pr merge https://github.com/bobmatnyc/trusty-tools/pull/5",
        "cd /Users/x/trusty-tools && gh pr merge 5",
        "gh api graphql -f query='mutation { mergePullRequest(input: {}) { x } }'",
    ] {
        assert!(denied(bash_in_other(command, other.path())), "{command}");
    }
    for command in [
        "gh pr merge 5",
        "gh pr merge 5 -R someone/else",
        "gh pr merge https://github.com/someone/else/pull/5",
        "GH_REPO=someone/else gh pr merge 5",
    ] {
        assert!(!denied(bash_in_other(command, other.path())), "{command}");
    }
}

/// FAILS ON 713ee76e83 (critic M2): `--disable-auto` as a flag value read as
/// the hold, and `-iX PUT` read as no method.
#[test]
fn merge_outside_tm_reads_the_hold_and_a_method_cluster_exactly_14782() {
    for command in [
        "gh pr merge 1 --squash --body \"--disable-auto\"",
        "gh pr merge 1 --squash --disable-auto",
        "gh api -iX PUT repos/bobmatnyc/trusty-tools/pulls/1/merge",
        "gh api -iXPUT repos/bobmatnyc/trusty-tools/pulls/1/merge",
    ] {
        assert!(denied(bash(command)), "{command}");
    }
    for command in [
        "gh pr merge 1 --disable-auto -R bobmatnyc/trusty-tools",
        "gh api -iX GET repos/bobmatnyc/trusty-tools/pulls/1/merge",
    ] {
        assert!(!denied(bash(command)), "{command}");
    }
}

/// Reads, the `--disable-auto` hold and `tm pr merge` itself run.
#[test]
fn merge_outside_tm_allows_reads_and_holds_14782() {
    for command in [
        "gh pr merge 42 --disable-auto",
        "gh pr view 42 --json state",
        "gh api repos/bobmatnyc/trusty-tools/pulls/42",
        "gh api repos/bobmatnyc/trusty-tools/pulls/42/merge",
        "gh api -X GET repos/bobmatnyc/trusty-tools/pulls/42/merge",
        "gh api graphql -f query='mutation { disablePullRequestAutoMerge(input: {pullRequestId: \"x\"}) { clientMutationId } }'",
        "tm pr merge 42",
        "grep -n 'gh pr merge' docs/x.md",
        "command -v gh",
    ] {
        assert!(!denied(bash(command)), "{command}");
    }
}

/// Ruling 8 (Architect 14:26Z): trusty-tools only. A call that names another
/// repository runs; the same call on trusty-tools, or naming none, is denied.
#[test]
fn merge_outside_tm_binds_trusty_tools_only_14782() {
    for command in [
        "gh pr merge 42 -R bobmatnyc/other",
        "gh -R github.com/someone/else pr merge 42 --auto",
        "gh api -X PUT repos/someone/else/pulls/42/merge",
        "curl -X PUT https://api.github.com/repos/someone/else/pulls/42/merge",
    ] {
        assert!(!denied(bash(command)), "{command}");
    }
    for command in [
        "gh pr merge 42 -R BobMatNYC/Trusty-Tools",
        "gh pr merge 42",
        "gh api graphql -f query='mutation { mergePullRequest(input: {}) { x } }'",
    ] {
        assert!(denied(bash(command)), "{command}");
    }
    let other = json!({"tool_name": "mcp__github__merge_pull_request",
        "tool_input": {"owner": "someone", "repo": "else", "pullNumber": 1}});
    assert!(!denied(other));
}

/// An MCP tool that merges or arms a merge is denied.
#[test]
fn merge_outside_tm_denies_an_mcp_merge_tool_14782() {
    for tool in [
        "mcp__github__merge_pull_request",
        "mcp__github__enable_pull_request_auto_merge",
    ] {
        let payload = json!({"tool_name": tool, "tool_input": {"owner": "bobmatnyc",
            "repo": "trusty-tools", "pullNumber": 1}});
        assert!(denied(payload), "{tool}");
    }
    let read = json!({"tool_name": "mcp__github__get_pull_request", "tool_input": {}});
    assert!(!denied(read));
}

/// Ruling 6: the rule reads the typed command, not a script it runs by path.
/// This test names that limit; it fails the day the rule starts reading one.
#[test]
fn merge_outside_tm_does_not_read_a_script_run_by_path_14782() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = dir.path().join("land.sh");
    std::fs::write(&script, "#!/bin/bash\ngh pr merge 42 --squash\n").expect("write");
    let command = format!("bash {}", script.display());
    assert_eq!(merge_in(&command), None);
    assert_eq!(merge_in(&script.display().to_string()), None);
}

/// An earlier rule's deny is kept, and the deny text names the way through.
#[test]
fn merge_outside_tm_keeps_an_earlier_deny_and_names_tm_pr_merge_14782() {
    let earlier = Verdict::Deny {
        check: "x",
        reason: "y".to_string(),
    };
    assert_eq!(check(earlier.clone(), &Ok(bash("gh pr merge 1"))), earlier);
    let Verdict::Deny { reason, .. } = check(Verdict::Allow, &Ok(bash("gh pr merge 1"))) else {
        panic!("a deny");
    };
    assert!(reason.contains("tm pr merge <n>"), "{reason}");
    assert!(reason.contains("[pm_guard] enabled = false"), "{reason}");
}

/// GP-058 is the entry for this rule.
#[test]
fn merge_outside_tm_policy_entry_is_gp_058() {
    let entry = trusty_mpm::core::guard_policy::find(MERGE_RULE).expect("a policy entry");
    assert_eq!(entry.id, "GP-058");
    assert_eq!(entry.source, "#14782");
}
