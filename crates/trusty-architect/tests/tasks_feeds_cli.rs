//! `trusty-architect-tasks dashboard-feed` and `board-feed` (#12299 W4b
//! slice 5): until the poller flip, every write lands in the trial store
//! (#12292 item 3), and a write path outside it is refused before anything
//! runs. Parity with the scripts is `tests/replay_feeds.rs`.
//!
//! Every name and path is synthetic.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

// See #10248: the gh stub goes through the crate's ETXTBSY-safe writer.
mod exec_stub;

fn w(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

/// A checkout with a watcher state, a ledger and one transcript root.
fn world(root: &Path) -> PathBuf {
    let co = root.join("checkout");
    w(&co.join("ARCHITECT.md"), "# test checkout\n");
    w(
        &co.join("inbox/token-watch-state.json"),
        "{\"files\": {}, \"open\": {}}",
    );
    w(
        &co.join("local/usage/ledger.jsonl"),
        "{\"account\": \"ops@example.com\", \"pct5h\": 1, \"ts\": \"2026-11-27T11:00:00Z\"}\n",
    );
    w(
        // #12299: `-Users-x` is the public-leak scan's allowed placeholder.
        &root.join("t/-Users-x-p/s-aa01/subagents/agent-a1.jsonl"),
        "{\"type\": \"user\"}\n",
    );
    w(
        &root.join("sess/1.json"),
        "{\"sessionId\": \"s-aa01\", \"tmux\": \"pm-alpha:0\"}",
    );
    co
}

fn run(co: &Path, root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_trusty-architect-tasks"))
        .args(args)
        .current_dir(co)
        .env_clear()
        .env("HOME", root.join("home"))
        .env("PATH", "/usr/bin:/bin")
        .env("TRANSCRIPT_BASE", root.join("t"))
        .env("SESSIONS_DIR", root.join("sess"))
        .output()
        .expect("run the binary")
}

/// Every file under `dir`, relative, sorted.
fn files(dir: &Path) -> Vec<String> {
    fn walk(base: &Path, d: &Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(base, &p, out);
            } else {
                out.push(
                    p.strip_prefix(base)
                        .expect("under")
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

#[test]
fn cli_feeds_write_only_under_the_shadow_dir() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let co = world(tmp.path());
    let before = files(&co);
    let out = run(&co, tmp.path(), &["dashboard-feed"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("accounts written: ops-example-com"),
        "{stdout}"
    );
    assert!(stdout.contains("1 sessions -> "), "{stdout}");
    let feed = co.join("local/cache/shadow/dashboard-feed.json");
    let text = std::fs::read_to_string(&feed).expect("the trial feed");
    assert!(text.contains("\"agents_active\": 1"), "{text}");
    let out = run(&co, tmp.path(), &["board-feed", "--force"]);
    assert_eq!(out.status.code(), Some(0));
    let new: Vec<String> = files(&co)
        .into_iter()
        .filter(|f| !before.contains(f))
        .collect();
    assert!(!new.is_empty());
    assert!(
        new.iter().all(|f| f.starts_with("local/cache/shadow/")),
        "a write left the trial store: {new:?}"
    );
}

#[test]
fn cli_feeds_refuse_a_live_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let co = world(tmp.path());
    let before = files(&co);
    for args in [
        &["dashboard-feed", "--out", "inbox/dashboard-feed.json"][..],
        &["dashboard-feed", "--store-root", "local/owner-queue"],
        &["dashboard-feed", "--out", "local/cache/shadow/../feed.json"],
        &["board-feed", "--state", "inbox/board-feed-state.json"],
        &["board-feed", "--store-root=local/owner-queue", "--dry-run"],
    ] {
        let out = run(&co, tmp.path(), args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains(": refusing --") && err.contains("until the poller flip"),
            "{err}"
        );
    }
    assert_eq!(files(&co), before, "a refused run wrote nothing");
}

#[test]
fn cli_board_feed_reports_a_bad_rig_and_exits_zero() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let co = world(tmp.path());
    w(&co.join("local/rig.json"), "{\"boards\": [{\"key\": 1}]}");
    let before = files(&co);
    let out = run(&co, tmp.path(), &["board-feed", "--force"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "the poller must never crash on this feed"
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.starts_with("board_feed: ERROR ConfigError: "),
        "{stdout}"
    );
    assert!(
        stdout.contains("boards[0].key: must be a string"),
        "{stdout}"
    );
    // #12299: a rig that does not load writes nothing, not even the trial store.
    assert_eq!(files(&co), before, "a bad rig wrote nothing");
}

#[test]
fn cli_board_feed_starts_gh_without_tokens_and_with_the_board_config_dir() {
    // #12299: `SystemGh` drops both token variables and sets `GH_CONFIG_DIR`.
    let tmp = tempfile::tempdir().expect("tempdir");
    let co = world(tmp.path());
    w(
        &co.join("local/rig.json"),
        "{\"boards\": [{\"key\": \"owner-a/45\", \"owner\": \"owner-a\", \"kind\": \"user\", \
         \"number\": 45, \"gh_config\": \"gh-x\", \"url\": \"https://host.example.com/u/45\", \
         \"sessions\": []}]}",
    );
    let stubs = tmp.path().join("stubs");
    std::fs::create_dir_all(&stubs).expect("mkdir");
    // The stub logs its environment and fails, so the run stops at the budget read.
    let script = format!("#!/bin/sh\nenv > '{}/gh-env-'$$\nexit 1\n", stubs.display());
    // See #10248: no write fd a sibling test's fork can inherit.
    exec_stub::write_executable(&stubs.join("gh"), script).expect("stub");
    let out = Command::new(env!("CARGO_BIN_EXE_trusty-architect-tasks"))
        .args(["board-feed", "--force"])
        .current_dir(&co)
        .env_clear()
        .env("HOME", tmp.path().join("home"))
        .env("PATH", format!("{}:/usr/bin:/bin", stubs.display()))
        .env("TRANSCRIPT_BASE", tmp.path().join("t"))
        .env("SESSIONS_DIR", tmp.path().join("sess"))
        .env("GH_TOKEN", "not-a-real-value-1")
        .env("GITHUB_TOKEN", "not-a-real-value-2")
        .env("GH_CONFIG_DIR", "inherited-dir")
        .output()
        .expect("run the binary");
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let envs: Vec<Vec<String>> = std::fs::read_dir(&stubs)
        .expect("stubs")
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("gh-env-"))
        .map(|e| {
            let text = std::fs::read_to_string(e.path()).expect("env log");
            text.lines().map(str::to_owned).collect()
        })
        .collect();
    assert!(
        !envs.is_empty(),
        "gh never ran: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let own = format!(
        "GH_CONFIG_DIR={}",
        // #12299: `gh-x` is the public-leak scan's allowed config-dir placeholder.
        tmp.path().join("home/.config/gh-x").display()
    );
    for env in &envs {
        let keys: Vec<&str> = env.iter().filter_map(|l| l.split('=').next()).collect();
        assert!(
            !env.iter()
                .any(|l| l.starts_with("GH_TOKEN=") || l.starts_with("GITHUB_TOKEN=")),
            "a token reached gh: {keys:?}"
        );
        let dirs: Vec<&String> = env
            .iter()
            .filter(|l| l.starts_with("GH_CONFIG_DIR="))
            .collect();
        assert_eq!(dirs, [&own], "{keys:?}");
    }
}
