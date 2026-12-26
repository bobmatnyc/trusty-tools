//! Counts the hooks' verdicts over a local list of recorded commands (#14108).
//!
//! Why: a stricter reading can refuse ordinary work. The cost shows only on
//! commands that sessions really ran, and that list never enters the
//! repository.
//! What: reads every `*.jsonl` in `$TM_HOOK_CORPUS`, one `{"id", "caller",
//! "cwd", "command"}` per line, and pipes each command through the built `tm`
//! as `--egress-guard`, `--pm-guard-shadow` and `--pm-guard`. Nothing is
//! executed. `cwd` is `main`, `worktree` or `other`; the operator's home in a
//! command is replaced by a scratch home, so no verdict depends on the real
//! one. The files, daemon and history a command saw when it ran are absent.
//! - `$TM_HOOK_CORPUS_MAX`: the most commands per caller, by lowest id
//!   (ids are hashes, so this is a stable random sample). Default 6,000.
//! - `$TM_HOOK_CORPUS_OUT`: writes `id, caller, hook, verdict` rows here.
//! - `$TM_HOOK_CORPUS_BASE`: such a file from an earlier build. The run then
//!   also counts what is newly refused and what is no longer refused.
//!
//! Only counts, policy ids and row ids are printed, never a command.
//! Test: `TM_HOOK_CORPUS=<dir> cargo test -p trusty-mpm --test integration --
//! --ignored --nocapture recorded_commands_are_counted_per_caller`.

use crate::common;
use trusty_common::install_paths::MPM_DIR_NAME;

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

const HOOKS: [&str; 3] = ["--egress-guard", "--pm-guard-shadow", "--pm-guard"];
const WORKERS: usize = 6;
const ALLOW: &str = "ALLOW";

struct Row {
    id: String,
    caller: String,
    cwd: String,
    command: String,
}

/// The rows of `dir`, at most `max` per caller.
fn rows(dir: &Path, max: usize) -> Vec<Row> {
    let mut by_caller: BTreeMap<String, Vec<Row>> = BTreeMap::new();
    for entry in std::fs::read_dir(dir).expect("read the corpus directory") {
        let path = entry.expect("directory entry").path();
        if path.extension().is_none_or(|e| e != "jsonl") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("read a corpus file");
        for (n, line) in text.lines().enumerate() {
            let row: Value = serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("{} line {}: {e}", path.display(), n + 1));
            let field = |name: &str| {
                row[name]
                    .as_str()
                    .unwrap_or_else(|| panic!("{} line {}: no {name}", path.display(), n + 1))
                    .to_owned()
            };
            let row = Row {
                id: field("id"),
                caller: field("caller"),
                cwd: field("cwd"),
                command: field("command"),
            };
            by_caller.entry(row.caller.clone()).or_default().push(row);
        }
    }
    let mut out = Vec::new();
    for (_, mut rows) in by_caller {
        rows.sort_by(|a, b| a.id.cmp(&b.id));
        rows.truncate(max);
        out.append(&mut rows);
    }
    out
}

/// A scratch home with a main checkout and a linked worktree of it.
struct Layout {
    _dir: tempfile::TempDir,
    home: PathBuf,
    data: PathBuf,
    main: PathBuf,
    worktree: PathBuf,
}

fn layout() -> Layout {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonical tempdir");
    let home = root.join("home");
    std::fs::create_dir_all(home.join(MPM_DIR_NAME)).expect("mkdir home");
    std::fs::write(home.join(MPM_DIR_NAME).join("config.toml"), "").expect("write config");
    common::write_disk_threshold(&home, 100);
    let main = home.join("trusty-mpm-projects/bobmatnyc/trusty-tools"); // path-literal: allow (fixture under a temporary home)
    std::fs::create_dir_all(&main).expect("mkdir main");
    let worktree = main.join(".worktrees/work");
    let tree = worktree.display().to_string();
    for args in [
        &["init", "-q", "-b", "main", "."][..],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "x",
        ],
        &["worktree", "add", "-q", "-b", "work", &tree],
    ] {
        let ok = Command::new("git")
            .args(args)
            .current_dir(&main)
            .status()
            .expect("git");
        assert!(ok.success(), "git {args:?}");
    }
    Layout {
        data: root.join("data"),
        _dir: dir,
        home,
        main,
        worktree,
    }
}

/// `ALLOW`, `LEASE` for a rewrite, or the policy id of the refusal.
fn verdict(at: &Layout, row: &Row, hook: &str, operator: &str) -> String {
    let cwd = match row.cwd.as_str() {
        "main" => &at.main,
        "worktree" => &at.worktree,
        _ => &at.home,
    };
    let command = row
        .command
        .replace(operator, &at.home.display().to_string());
    let mut payload = json!({
        "hook_event_name": "PreToolUse",
        // One session per row: the file-change budget counts per session.
        "session_id": format!("corpus-{}", row.id),
        "tool_use_id": "tu-corpus",
        "cwd": cwd,
        "tool_name": "Bash",
        "tool_input": { "command": command },
    });
    if row.caller == "subagent" {
        payload["agent_id"] = json!("agent-corpus");
        payload["agent_type"] = json!("rust-engineer");
    }
    let mut child = common::tm_command_in(&at.home)
        .args(["--url", "http://127.0.0.1:1", "hook", hook])
        .current_dir(cwd)
        .env("CLAUDE_PROJECT_DIR", cwd)
        .env("TRUSTY_DATA_DIR_OVERRIDE", &at.data)
        .env_remove("TRUSTY_MPM_DISABLE_HOOKS")
        .env_remove("TRUSTY_MPM_PM_UNRESTRICTED")
        .env_remove("TRUSTY_MPM_PM_DENY_BY_DEFAULT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn tm hook");
    let _ = child
        .stdin
        .take()
        .expect("stdin")
        .write_all(payload.to_string().as_bytes());
    let out = child.wait_with_output().expect("wait for the hook");
    assert!(out.status.success(), "row {}: the hook exits 0", row.id);
    let text = String::from_utf8_lossy(&out.stdout);
    if text.trim().is_empty() {
        return ALLOW.to_owned();
    }
    let answer: Value = serde_json::from_str(text.trim())
        .unwrap_or_else(|e| panic!("row {}: not one JSON answer: {e}", row.id));
    let answer = &answer["hookSpecificOutput"];
    if answer["permissionDecision"] != "deny" {
        let leased = answer["updatedInput"]["command"]
            .as_str()
            .is_some_and(|c| c.contains(" build-lease "));
        return if leased { "LEASE" } else { ALLOW }.to_owned();
    }
    let reason = answer["permissionDecisionReason"].as_str().unwrap_or("");
    // The tag is `[policy GP-000 name; source: …]`.
    reason
        .rsplit_once("[policy ")
        .and_then(|(_, tag)| tag.split(';').next())
        .map(|tag| tag.replace(' ', ":"))
        .or_else(|| {
            let rule = reason.strip_prefix(common::PM_GUARD_REFUSAL_PREFIX)?;
            Some(rule.split_whitespace().take(2).collect())
        })
        .unwrap_or_else(|| "DENY".to_owned())
}

fn refused(verdict: &str) -> bool {
    verdict != ALLOW && verdict != "LEASE"
}

/// Dev-only: needs a corpus outside the repository.
#[test]
#[ignore = "dev: reads a local corpus named by TM_HOOK_CORPUS"]
fn recorded_commands_are_counted_per_caller() {
    let dir = std::env::var_os("TM_HOOK_CORPUS").expect("TM_HOOK_CORPUS names the corpus");
    let max = std::env::var("TM_HOOK_CORPUS_MAX")
        .map_or(6_000, |v| v.parse().expect("TM_HOOK_CORPUS_MAX is a count"));
    let operator = common::operator_home()
        .expect("a home")
        .display()
        .to_string();
    let rows = rows(Path::new(&dir), max);
    assert!(!rows.is_empty(), "the corpus is empty");
    let at = layout();
    let next = AtomicUsize::new(0);
    let found = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..WORKERS {
            scope.spawn(|| {
                while let Some(row) = rows.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let got = HOOKS.map(|hook| verdict(&at, row, hook, &operator));
                    found.lock().expect("no worker failed").push((
                        row.id.as_str(),
                        row.caller.as_str(),
                        got,
                    ));
                }
            });
        }
    });
    let mut found = found.into_inner().expect("no worker failed");
    found.sort_unstable();
    assert_eq!(found.len(), rows.len(), "every row is judged");

    let mut table = String::new();
    // (caller, hook) → total, refused; and per policy id.
    let mut kinds: BTreeMap<(&str, &str), BTreeMap<&str, usize>> = BTreeMap::new();
    for (id, caller, got) in &found {
        for (hook, verdict) in HOOKS.iter().zip(got) {
            writeln!(table, "{id}\t{caller}\t{hook}\t{verdict}").expect("write to a string");
            *kinds
                .entry((*caller, *hook))
                .or_default()
                .entry(verdict)
                .or_default() += 1;
        }
    }
    for ((caller, hook), by_kind) in &kinds {
        let total: usize = by_kind.values().sum();
        let no: usize = by_kind
            .iter()
            .filter(|(kind, _)| refused(kind))
            .map(|(_, n)| n)
            .sum();
        println!("COUNT\t{caller}\t{hook}\ttotal={total}\trefused={no}");
        for (kind, n) in by_kind {
            println!("KIND\t{caller}\t{hook}\t{kind}\t{n}");
        }
    }
    if let Some(out) = std::env::var_os("TM_HOOK_CORPUS_OUT") {
        std::fs::write(out, &table).expect("write the verdicts");
    }
    if let Some(base) = std::env::var_os("TM_HOOK_CORPUS_BASE") {
        let base = std::fs::read_to_string(base).expect("read the base verdicts");
        compare(&base, &table);
    }
}

/// Print each change between two verdict tables; fail on a lifted refusal.
fn compare(base: &str, now: &str) {
    let base: HashMap<&str, &str> = base.lines().filter_map(|l| l.rsplit_once('\t')).collect();
    let (mut newly, mut lifted, mut unknown) = (BTreeMap::new(), Vec::new(), 0usize);
    for (key, verdict) in now.lines().filter_map(|l| l.rsplit_once('\t')) {
        let Some(was) = base.get(key) else {
            unknown += 1;
            continue;
        };
        let group = key.split_once('\t').map_or(key, |(_, rest)| rest);
        if refused(verdict) && !refused(was) {
            println!("NEW\t{key}\t{verdict}");
            *newly.entry((group, verdict)).or_insert(0usize) += 1;
        } else if refused(was) && !refused(verdict) {
            lifted.push(key);
        }
    }
    for ((group, kind), n) in &newly {
        println!("NEWLY-REFUSED\t{group}\t{kind}\t{n}");
    }
    println!(
        "COMPARED\tnewly={}\tlifted={}\tnot in the base={unknown}",
        newly.values().sum::<usize>(),
        lifted.len()
    );
    assert!(lifted.is_empty(), "no longer refused: {lifted:?}");
}
