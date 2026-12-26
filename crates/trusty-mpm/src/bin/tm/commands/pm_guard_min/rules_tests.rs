//! Tests for [`super`] and [`super::super::rules_git`] (#11431).

use std::path::Path;
use std::process::Command;

use serde_json::json;
use tempfile::TempDir;

use super::super::rules_git::repo_slug;
use super::*;

fn env_in(home: &Path, cwd: &Path) -> GuardEnv {
    GuardEnv {
        home: home.to_path_buf(),
        project_dir: None,
        cwd: cwd.to_path_buf(),
        r5_allow: Vec::new(),
        architect: false,
        binding: Binding::unbound(),
    }
}

fn bash(cmd: &str, env: &GuardEnv) -> Option<&'static str> {
    evaluate("Bash", &json!({ "command": cmd }), env)
        .0
        .map(|h| h.rule)
}

fn home() -> TempDir {
    tempfile::tempdir().unwrap()
}

/// #10690 (ruling D0u): a project settings file that exists but cannot be
/// read may hold a guard entry, so the write is refused. Before the fix the
/// read error counted as "no guard entry" and the write was allowed.
#[test]
fn an_unreadable_project_settings_file_is_an_r1_hit() {
    use std::os::unix::fs::PermissionsExt;
    let h = home();
    let dir = h.path().join("proj/.claude");
    std::fs::create_dir_all(&dir).unwrap();
    let settings = dir.join("settings.json");
    std::fs::write(&settings, "{\"hooks\":\"tm hook --pm-guard\"}").unwrap();
    let env = env_in(h.path(), h.path());
    let write = json!({ "file_path": settings, "content": "{}" });
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        // Root reads a 0o000 file, so the unreadable arm cannot be built.
        eprintln!("SKIPPED an_unreadable_project_settings_file_is_an_r1_hit: running as root");
        return;
    }
    std::fs::set_permissions(&settings, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert!(
        std::fs::read_to_string(&settings).is_err(),
        "0o000 is unreadable"
    );
    let got = evaluate("Write", &write, &env).0.map(|h| h.rule);
    std::fs::set_permissions(&settings, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(got, Some("R1"), "an unreadable settings file is refused");
    // Absent file: no guard entry to protect, so a plain write passes.
    std::fs::remove_file(&settings).unwrap();
    assert_eq!(evaluate("Write", &write, &env).0.map(|h| h.rule), None);
}

/// #11821 P3: install.toml relocates the config dir, so it is an anchor, and
/// the relocated dir's config files are anchors alongside the `$HOME` ones.
#[test]
fn r1_flags_the_install_file_and_a_relocated_config_dir() {
    let h = home();
    let env = env_in(h.path(), h.path());
    assert_eq!(
        bash("echo x > ~/.trusty-tools/install.toml", &env), // path-literal: allow (guard input)
        Some("R1")
    );
    let cfg = h.path().join("cfg");
    let install = trusty_common::install_paths::install_file_path(h.path());
    std::fs::create_dir_all(install.parent().unwrap()).unwrap();
    std::fs::write(
        install,
        format!("config_dir = {:?}\n", cfg.display().to_string()),
    )
    .unwrap();
    for rel in [
        ".trusty-mpm/config.toml",
        ".trusty-tools/trusty-mpm/config.yaml",
    ] {
        let cmd = format!("echo x > {}", cfg.join(rel).display());
        assert_eq!(bash(&cmd, &env), Some("R1"), "{cmd}");
    }
    let cmd = "echo x > ~/.trusty-mpm/config.toml"; // path-literal: allow (guard input)
    assert_eq!(bash(cmd, &env), Some("R1"));
}

#[test]
fn r1_flags_writes_to_each_anchor() {
    let h = home();
    let env = env_in(h.path(), h.path());
    let settings = h.path().join(".claude/settings.json");
    let write = json!({ "file_path": settings, "content": "{}" });
    assert_eq!(
        evaluate("Write", &write, &env).0.map(|h| h.rule),
        Some("R1")
    );
    for cmd in [
        "echo x > ~/.cargo/bin/tm",
        "cp ./tm ~/.cargo/bin/trusty-mpm",
        "tee -a ~/.trusty-mpm/config.toml < /dev/null", // path-literal: allow (guard input)
        // #12419: the #8439 in-place forms, on a trusty job plist.
        "plutil -extract ProgramArguments json ~/Library/LaunchAgents/com.trusty.a.plist",
        "sed -i '' s/a/b/ ~/.claude/settings.local.json",
        "rm ~/Library/LaunchAgents/com.trusty.mpm.plist",
        "plutil -convert xml1 ~/Library/LaunchAgents/com.trusty.a.plist",
        "perl -pi -e s/a/b/ ~/Library/LaunchAgents/com.trusty.a.plist",
        "plutil -convert xml1 -o ~/.cargo/bin/tm in.plist",
    ] {
        assert_eq!(bash(cmd, &env), Some("R1"), "{cmd}");
    }
    // #12419 fix round (#8439): plutil rewriting any plist in place is refused.
    for cmd in [
        "plutil -extract ProgramArguments json ~/Library/LaunchAgents/com.example.a.plist",
        "plutil -convert xml1 ~/Library/Preferences/com.example.plist",
    ] {
        assert_eq!(bash(cmd, &env), Some("R1"), "{cmd}");
    }
    for cmd in [
        // #12419: a plist that is not a trusty job is no longer an anchor.
        "perl -pi -e s/a/b/ ~/Library/Preferences/com.example.plist",
        "plutil -extract ProgramArguments json -o - ~/Library/LaunchAgents/com.example.a.plist",
        "cat ~/.claude/settings.json",
        "echo x > ~/notes.md",
    ] {
        assert_eq!(bash(cmd, &env), None, "{cmd}");
    }
    // A project-tier settings Edit is a rule-1 fact only when it names the guard.
    let project = h.path().join("repo/.claude/settings.json");
    let plain = json!({ "file_path": project, "old_string": "\"a\"", "new_string": "\"b\"" });
    assert_eq!(evaluate("Edit", &plain, &env).0, None);
    let guard =
        json!({ "file_path": project, "old_string": "tm hook --pm-guard", "new_string": "" });
    assert_eq!(evaluate("Edit", &guard, &env).0.map(|h| h.rule), Some("R1"));
}

#[test]
fn r2_flags_each_destructive_shape() {
    let h = home();
    let env = env_in(h.path(), h.path());
    for cmd in [
        "git push --force origin main",
        "git push -f origin main 2>&1 | tail -3",
        "git push origin +main",
        "git push --force-with-lease=main origin HEAD:refs/heads/main",
        "git -C /tmp reset --hard origin/main",
        "git clean -fdx",
        "git clean -f -d",
        "git branch -D master",
        "rm -rf ~",
        "rm -r -f /",
        "rm -rf ~/*",
        "rm -fr \"$HOME\"",
        "git worktree remove --force ~",
        "echo $(rm -rf ~)",
        "git branch -D feat/unmerged",
        "git branch --delete --force feat/x",
        "git worktree remove --force .claude/worktrees/agent-1",
        "sudo dd if=/dev/zero of=/dev/rdisk4 bs=1m",
        "wipefs -a /dev/disk3",
        "diskutil eraseDisk APFS X disk3",
    ] {
        assert_eq!(bash(cmd, &env), Some("R2"), "{cmd}");
    }
}

#[test]
fn r2_leaves_everyday_git_alone() {
    let h = home();
    let env = env_in(h.path(), h.path());
    for cmd in [
        "git push origin feat/x",
        "git push --force-with-lease origin feat/x",
        "git push -u origin HEAD:feat/x",
        "git reset --soft HEAD~1",
        "git clean -n",
        "git branch -d feat/x",
        "git checkout -- src/lib.rs",
        "dd if=a.img of=b.img",
        "rm -rf target/debug ~/scratch/x",
        "git worktree remove .claude/worktrees/agent-1",
        "rm -rf $DIR",
        "cargo test -p trusty-mpm --no-fail-fast",
    ] {
        assert_eq!(bash(cmd, &env), None, "{cmd}");
    }
}

#[test]
fn the_architect_runs_rule_one_only() {
    let h = home();
    let env = GuardEnv {
        architect: true,
        ..env_in(h.path(), h.path())
    };
    assert_eq!(bash("rm -rf ~", &env), None);
    assert_eq!(bash("gh api -X DELETE repos/a/b", &env), None);
    assert_eq!(bash("echo x > ~/.claude/settings.json", &env), Some("R1"));
}

fn git_repo(dir: &Path, origin: &str) {
    std::fs::create_dir_all(dir).unwrap();
    for args in [vec!["init", "-q"], vec!["remote", "add", "origin", origin]] {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(&args)
            .status()
            .unwrap();
        assert!(ok.success());
    }
}

#[test]
fn r2_discarding_work_counts_only_in_a_main_checkout() {
    let h = home();
    let main = h.path().join("main");
    git_repo(&main, "git@github.com:owner/repo.git");
    let env = env_in(h.path(), &main);
    for cmd in [
        "git checkout -- notes.md",
        "git checkout HEAD -- notes.md",
        "git checkout 5fc18e4^ -- notes.md",
        "git checkout .",
        "git restore notes.md",
    ] {
        assert_eq!(bash(cmd, &env), Some("R2"), "{cmd}");
    }
    for cmd in [
        "git checkout -b feat/x",
        "git restore --staged notes.md",
        "git checkout main",
    ] {
        assert_eq!(bash(cmd, &env), None, "{cmd}");
    }
}

/// A bare repository on branch `feat` whose `origin` is `x/y`.
fn bare_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    let origin = "https://github.com/x/y";
    for args in [
        vec!["init", "-q", "--bare", "-b", "feat"],
        vec!["--git-dir=.", "remote", "add", "origin", origin],
    ] {
        let ok = Command::new("git").arg("-C").arg(dir).args(&args).status();
        assert!(ok.unwrap().success(), "{args:?}");
    }
}

/// Git reads nothing from a bare repository it finds only by its directory;
/// the rules must not take that for "no repository".
#[test]
fn r2_and_r3_flag_what_git_did_not_read_in_a_bare_directory() {
    let h = home();
    let session = h.path().join("session");
    git_repo(&session, "git@github.com:Owner/Repo.git");
    let bare = h.path().join("bare");
    bare_repo(&bare);
    let plain = h.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let judge = |cwd: &Path, cmd: &str| {
        let env = GuardEnv {
            project_dir: Some(session.clone()),
            ..env_in(h.path(), cwd)
        };
        bash(cmd, &env)
    };
    for (cmd, want) in [
        ("git checkout -- notes.md", "R2"),
        ("git restore notes.md", "R2"),
        // The branch is `feat`: a hit only because git did not read it.
        ("git push --force origin", "R2"),
        ("git push origin HEAD:feat", "R3"),
    ] {
        assert_eq!(judge(&bare, cmd), Some(want), "bare: {cmd}");
        assert_eq!(judge(&plain, cmd), None, "no repository: {cmd}");
        let missing = h.path().join("missing");
        assert_eq!(judge(&missing, cmd), None, "no directory: {cmd}");
    }
}

/// Accepted: R3 only logs, and the session's own repository is not known.
#[test]
fn r3_logs_every_push_of_a_session_whose_project_is_bare() {
    let h = home();
    let bare = h.path().join("bare");
    bare_repo(&bare);
    let checkout = h.path().join("checkout");
    git_repo(&checkout, "https://github.com/x/y");
    let env = GuardEnv {
        project_dir: Some(bare),
        ..env_in(h.path(), &checkout)
    };
    assert_eq!(bash("git push origin feat", &env), Some("R3"));
}

#[test]
fn r3_flags_a_push_to_another_repo() {
    let h = home();
    let session = h.path().join("session");
    let other = h.path().join("other");
    git_repo(&session, "git@github.com:Owner/Repo.git");
    git_repo(&other, "https://github.com/someone/else");
    let env = GuardEnv {
        project_dir: Some(session.clone()),
        ..env_in(h.path(), &other)
    };
    assert_eq!(bash("git push origin feat/x", &env), Some("R3"));
    let env = GuardEnv {
        cwd: session,
        ..env
    };
    assert_eq!(
        bash("git push https://github.com/x/y feat/x", &env),
        Some("R3")
    );
}

#[test]
fn r3_allows_a_push_to_the_session_repo() {
    let h = home();
    let session = h.path().join("session");
    git_repo(&session, "git@github.com:Owner/Repo.git");
    let env = GuardEnv {
        project_dir: Some(session.clone()),
        ..env_in(h.path(), &session)
    };
    assert_eq!(bash("git push origin feat/x", &env), None);
    assert_eq!(bash("git push -o ci.skip origin feat/x", &env), None);
    assert_eq!(bash("git push ../mirror feat/x", &env), None);
    assert_eq!(bash("git push /srv/backup.git feat/x", &env), None);
    assert_eq!(
        bash("git push https://github.com/owner/repo.git feat/x", &env),
        None
    );
    assert_eq!(repo_slug("git@github.com:Owner/Repo.git"), "owner/repo");
    assert_eq!(repo_slug("https://github.com/owner/repo/"), "owner/repo");
}

#[test]
fn r5_flags_delete_verbs_unless_allowed() {
    let h = home();
    let env = env_in(h.path(), h.path());
    for cmd in [
        "gh api -X DELETE repos/x/y",
        "gh api --method=delete repos/x/y/git/refs/heads/z",
        "gh api -XDELETE /repos/x/y",
        "gh repo delete x/y --yes",
        "aws s3 rb s3://bucket --force",
        "aws ec2 terminate-instances --instance-ids i-1",
        "aws dynamodb delete-table --table-name t",
        "vercel rm my-app --yes",
        "fly apps destroy my-app",
        "kubectl delete pod p",
    ] {
        assert_eq!(bash(cmd, &env), Some("R5"), "{cmd}");
    }
    for cmd in [
        "gh api repos/x/y",
        "gh api -X PATCH repos/x/y",
        "aws s3 ls",
        "vercel deploy",
    ] {
        assert_eq!(bash(cmd, &env), None, "{cmd}");
    }
    let allowed = GuardEnv {
        r5_allow: vec!["gh api -X DELETE repos/x/".into()],
        ..env
    };
    assert_eq!(bash("gh api -X DELETE repos/x/y", &allowed), None);
    assert_eq!(bash("gh api -X DELETE repos/z/y", &allowed), Some("R5"));
}
