//! #14224: the live mode of `dashboard-feed` and `board-feed`, the writers of
//! the `accounts` documents and of the `sessions` documents' `board` field.
//!
//! The parity proof is the Python recordings of tests/replay_feeds.rs, run a
//! second time in live mode. Their `driver.py` pointed the scripts' defaults
//! at the trial store; [`on_live_paths`] renames those paths, in the inputs
//! and in the recorded output alike, and changes no recorded value. The other
//! tests are rules read from the scripts, not recordings.
//!
//! Every name and path is synthetic.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use trusty_architect::replay::{Recording, Target, load, replay};

// See #10248: stubs go through the crate's ETXTBSY-safe writer.
mod exec_stub;
mod open_cases;
mod replay_support;

/// The list of cases not compared with Python in live mode (`fixtures/open_cases/`).
const OPEN: &str = "14224-feeds";
const LIVE: &str = "TRUSTY_ARCHITECT_FEEDS_LIVE";
const ACCOUNT: &str = "local/owner-queue/accounts/ops-example-com.json";

/// `rec` with every trial-store path renamed to its live place.
fn on_live_paths(rec: &Recording, tmp: &Path) -> Recording {
    // `token_watch.INBOX` follows the variable; `board_feed.STATE_PATH` does not.
    let inbox = rec
        .env
        .get("SUPERVISOR_INBOX_DIR")
        .map_or("inbox", |v| v.trim_start_matches("{ROOT}/"));
    let text = serde_json::to_string(rec)
        .expect("a recording is JSON")
        .replace(
            "local/cache/shadow/dashboard-feed.json",
            &format!("{inbox}/dashboard-feed.json"),
        )
        .replace(
            "local/cache/shadow/board-feed-state.json",
            "inbox/board-feed-state.json",
        )
        .replace("local/cache/shadow/owner-queue", "local/owner-queue")
        // An explicit `--out`, `--state` or `--store-root`: live mode takes any path.
        .replace("local/cache/shadow/", "elsewhere/");
    assert!(!text.contains("cache/shadow"), "a trial path is left");
    let path = tmp.join("live.json");
    std::fs::write(&path, text).expect("write");
    let mut rec = load(&path).expect("a renamed recording still loads");
    rec.env.insert(LIVE.into(), "1".into());
    rec
}

/// Replays `fixtures/replay/<script>` on the live paths; returns the number
/// of recordings compared and every path under `local/owner-queue/` they
/// write. A recording listed as open is not counted, and must still differ.
fn replay_live(script: &str) -> (usize, Vec<String>) {
    let open = open_cases::load(OPEN);
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/replay")
        .join(script);
    let target = Target {
        program: replay_support::build_example("replay_port"),
        prefix: vec![script.to_owned()],
    };
    let parent = BTreeMap::from([("PATH".to_owned(), std::env::var("PATH").unwrap_or_default())]);
    let tmp = tempfile::tempdir().expect("tempdir");
    let (mut n, mut stored, mut bad) = (0, Vec::new(), Vec::new());
    for entry in std::fs::read_dir(&dir).expect("recordings") {
        let path = entry.expect("entry").path();
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let rec = on_live_paths(&load(&path).expect("recording"), tmp.path());
        let found = replay(&rec, &target, &parent, Duration::from_secs(30)).expect("replay");
        let case = format!("{script}_live/{name}");
        if open.iter().any(|c| c.name == case) {
            if found.is_empty() {
                bad.push(format!("{case} replays clean: delete its line"));
            }
            continue;
        }
        if !found.is_empty() {
            let lines: Vec<String> = found.iter().map(ToString::to_string).collect();
            bad.push(format!("{}: {}", path.display(), lines.join("; ")));
        }
        n += 1;
        stored.extend(
            rec.writes
                .into_keys()
                .filter(|k| k.starts_with("local/owner-queue/") && k.ends_with(".json")),
        );
    }
    assert!(bad.is_empty(), "{script}:\n{}", bad.join("\n"));
    (n, stored)
}

#[test]
fn live_dashboard_feed_replays_the_python_recordings_on_the_live_paths() {
    let (n, stored) = replay_live("dashboard_feed");
    assert_eq!(n, 15);
    assert!(stored.iter().any(|p| p == ACCOUNT), "{stored:?}");
    // A stale account's deletion is among the compared writes.
    assert!(
        stored
            .iter()
            .any(|p| p.ends_with("accounts/stale-example-com.json")),
        "{stored:?}"
    );
}

#[test]
fn live_board_feed_replays_the_python_recordings_on_the_live_paths() {
    // `no-rig` is listed as open: `a_live_board_feed_without_a_board_table_stops`.
    let (n, stored) = replay_live("board_feed");
    assert_eq!(n, 12);
    assert!(
        stored
            .iter()
            .any(|p| p == "local/owner-queue/sessions/S01.json"),
        "{stored:?}"
    );
}

/// Prints the cases not compared in live mode, and keeps their list true:
/// each generator case is recorded or listed, never both. A live case with
/// the name of a trial recording is compared through it ([`replay_live`]).
#[test]
fn feeds_open_cases_are_exactly_the_unrecorded_cases() {
    let open = open_cases::load(OPEN);
    open_cases::announce(&open);
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/replay");
    let has = |script: &str, name: &str| dir.join(script).join(format!("{name}.json")).is_file();
    let trial = |script: &str, name: &str| {
        script
            .strip_suffix("_live")
            .is_some_and(|script| has(script, name))
    };
    let made = open_cases::generator_cases("replay/gen_feeds.py");
    let made = made.as_object().expect("scripts");
    let mut bad = Vec::new();
    for (script, names) in made {
        for name in names.as_array().expect("names") {
            let name = name.as_str().expect("a name");
            let case = format!("{script}/{name}");
            let listed = open.iter().any(|c| c.name == case);
            if !listed && !has(script, name) && !trial(script, name) {
                bad.push(format!("{case}: neither recorded nor listed"));
            }
        }
    }
    for c in &open {
        let (script, name) = c.name.split_once('/').expect("<script>/<case>");
        if has(script, name) {
            bad.push(format!(
                "{}: has a recording; replay it in this file and delete its line",
                c.name
            ));
        }
        let known = made
            .get(script)
            .and_then(|n| n.as_array())
            .is_some_and(|n| n.iter().any(|n| n == name));
        // `replay_live` proves a listed trial recording still differs.
        if !known && !trial(script, name) {
            bad.push(format!("{}: no such generator case", c.name));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

fn w(path: &Path, text: &[u8]) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

/// A checkout with one ledger account and one registry session, plus an empty
/// directory for stubs, first on `PATH`.
fn world(root: &Path) -> PathBuf {
    let co = root.join("checkout");
    w(&co.join("ARCHITECT.md"), b"# test checkout\n");
    w(
        &co.join("local/usage/ledger.jsonl"),
        b"{\"account\": \"ops@example.com\", \"pct5h\": 1, \"ts\": \"2026-11-27T11:00:00Z\"}\n",
    );
    w(
        &root.join("sess/1.json"),
        b"{\"sessionId\": \"s-aa01\", \"tmux\": \"pm-abcdefghijklmnopqrst:0\"}",
    );
    std::fs::create_dir_all(root.join("stubs")).expect("mkdir");
    co
}

fn command(co: &Path, root: &Path, live: Option<&str>, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_trusty-architect-tasks"));
    c.args(args)
        .current_dir(co)
        .env_clear()
        .env("HOME", root.join("home"))
        // Only the stubs: a host's own tmux is never asked.
        .env("PATH", root.join("stubs"))
        .env("TRANSCRIPT_BASE", root.join("t"))
        .env("SESSIONS_DIR", root.join("sess"));
    if let Some(v) = live {
        c.env(LIVE, v);
    }
    c
}

fn run(co: &Path, root: &Path, live: Option<&str>, args: &[&str]) -> Output {
    command(co, root, live, args).output().expect("run")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// Every file under `dir` with its bytes, by relative path.
fn files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(base: &Path, d: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for e in std::fs::read_dir(d).expect("read_dir") {
            let p = e.expect("entry").path();
            if p.is_dir() {
                walk(base, &p, out);
            } else {
                let rel = p.strip_prefix(base).expect("under").to_string_lossy();
                out.insert(rel.into_owned(), std::fs::read(&p).expect("read"));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

#[test]
fn only_the_exact_value_one_switches_live_mode_on() {
    for v in [
        None,
        Some(""),
        Some("0"),
        Some(" 1"),
        Some("1 "),
        Some("01"),
        Some("true"),
        Some("live"),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let co = world(tmp.path());
        let before = files(&co);
        for args in [
            &["dashboard-feed", "--store-root", "local/owner-queue"][..],
            &["dashboard-feed", "--out", "inbox/dashboard-feed.json"],
            &["board-feed", "--store-root", "local/owner-queue"],
            &["board-feed", "--state", "inbox/board-feed-state.json"],
        ] {
            let out = run(&co, tmp.path(), v, args);
            assert_eq!(out.status.code(), Some(2), "{v:?} {args:?}");
            assert!(text(&out.stderr).contains(": refusing --"), "{v:?}");
        }
        assert_eq!(files(&co), before, "{v:?}: a refused run wrote");
        let out = run(&co, tmp.path(), v, &["dashboard-feed"]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        let new: Vec<String> = files(&co)
            .into_keys()
            .filter(|k| !before.contains_key(k))
            .collect();
        assert!(!new.is_empty());
        assert!(
            new.iter().all(|k| k.starts_with("local/cache/shadow/")),
            "{v:?}: a write left the trial store: {new:?}"
        );
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let co = world(tmp.path());
    let out = run(&co, tmp.path(), Some("1"), &["dashboard-feed"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(co.join(ACCOUNT).is_file(), "live mode writes the record");
    assert!(co.join("inbox/dashboard-feed.json").is_file());
    assert!(
        !co.join("local/cache").exists(),
        "nothing in the trial store"
    );
}

#[test]
fn an_unreadable_ledger_leaves_the_accounts_and_is_reported() {
    // `main`: an OSError is one stderr line and exit 0; a UnicodeDecodeError
    // is not caught (exit 1); an absent ledger is `{}` and drops nothing.
    let stored = b"{\"account\": \"old@example.com\", \"version\": 3}\n";
    let doc = "local/owner-queue/accounts/old-example-com.json";
    for (ledger, code, says) in [
        ("local/usage", 0, "dashboard_feed: accounts not written ("),
        ("bad.jsonl", 1, "dashboard_feed: UnicodeDecodeError: "),
        ("absent.jsonl", 0, ""),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let co = world(tmp.path());
        w(&co.join(doc), stored);
        w(
            &co.join("bad.jsonl"),
            b"{\"account\": \"\xff@example.com\"}\n",
        );
        let args = ["dashboard-feed", "--ledger", ledger];
        let out = run(&co, tmp.path(), Some("1"), &args);
        let err = text(&out.stderr);
        assert_eq!(out.status.code(), Some(code), "{ledger}: {err}");
        assert!(err.starts_with(says), "{ledger}: {err}");
        assert_eq!(says.is_empty(), err.is_empty(), "{ledger}: {err}");
        assert_eq!(std::fs::read(co.join(doc)).expect("read"), stored);
        assert!(!co.join(ACCOUNT).exists(), "{ledger}");
    }
}

#[test]
fn a_held_store_lock_keeps_the_live_accounts_write_waiting() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let co = world(tmp.path());
    let lock = co.join("local/owner-queue/.lock");
    w(&lock, b"");
    let file = std::fs::File::options()
        .append(true)
        .open(&lock)
        .expect("open the lock");
    let mut lock = fd_lock::RwLock::new(file);
    let held = lock.write().expect("take the lock");
    let mut child = command(&co, tmp.path(), Some("1"), &["dashboard-feed"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("spawn");
    // The feed file is written just before the accounts.
    let start = Instant::now();
    while !co.join("inbox/dashboard-feed.json").exists() {
        assert!(start.elapsed() < Duration::from_secs(30), "no feed file");
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(300));
    assert!(child.try_wait().expect("try_wait").is_none(), "no wait");
    assert!(!co.join(ACCOUNT).exists(), "written under a foreign lock");
    drop(held);
    assert!(child.wait().expect("wait").success());
    assert!(co.join(ACCOUNT).is_file());
}

#[test]
fn a_cut_registry_name_is_restored_from_live_tmux() {
    let cut = "pm-abcdefghijklmnopqrst";
    let full = "pm-abcdefghijklmnopqrstuvwxyz";
    for (names, exit, want) in [
        (format!("pm-other\n{full}\n"), 0, full),
        // Two candidates, or a tmux that cannot be asked: the name stays cut.
        (format!("{full}\n{full}2\n"), 0, cut),
        (format!("{full}\n"), 1, cut),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let co = world(tmp.path());
        let stub = format!(
            "#!/bin/sh\n[ \"$*\" = 'list-sessions -F #{{session_name}}' ] || exit 9\nprintf '%s' '{names}'\nexit {exit}\n"
        );
        exec_stub::write_executable(&tmp.path().join("stubs/tmux"), stub).expect("stub");
        let out = run(&co, tmp.path(), Some("1"), &["dashboard-feed"]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        let feed: serde_json::Value = serde_json::from_slice(
            &std::fs::read(co.join("inbox/dashboard-feed.json")).expect("feed"),
        )
        .expect("JSON");
        let got: Vec<&String> = feed["sessions"].as_object().expect("rows").keys().collect();
        assert_eq!(got, [want], "exit {exit}, {names:?}");
    }
}

#[test]
fn a_github_cooldown_stops_the_board_feed_before_any_gh_call() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let co = world(tmp.path());
    w(&co.join("local/rig.json"), RIG);
    let doc = "local/owner-queue/sessions/S01.json";
    w(&co.join(doc), b"{\"name\": \"pm-alpha\", \"version\": 2}\n");
    let called = tmp.path().join("gh-called");
    let stub = format!("#!/bin/sh\n: > '{}'\nexit 1\n", called.display());
    exec_stub::write_executable(&tmp.path().join("stubs/gh"), stub).expect("stub");
    let stamp = co.join("inbox/gh-cooldown.json");
    // 2100-01-01T00:00:00Z
    w(&stamp, b"{\"until\": 4102444800}");
    let before = files(&co);
    let out = run(&co, tmp.path(), Some("1"), &["board-feed", "--force"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "board_feed: GitHub cooldown until 00:00:00Z; gh calls skipped\n"
    );
    assert!(!called.exists(), "gh ran during the cooldown");
    assert_eq!(files(&co), before);
    // Over, or unreadable: the run goes on, and the failed gh read keeps the record.
    for s in [&b"{\"until\": 1}"[..], b"{oops"] {
        let _ = std::fs::remove_file(&called);
        w(&stamp, s);
        let out = run(&co, tmp.path(), Some("1"), &["board-feed", "--force"]);
        assert_eq!(out.status.code(), Some(0));
        assert!(text(&out.stdout).contains("budget not read ("));
        assert!(called.exists(), "gh was not asked");
        assert_eq!(
            std::fs::read(co.join(doc)).expect("read"),
            before[doc],
            "a failed read changed the record"
        );
    }
}

/// A board table with one board for session `pm-alpha`.
const RIG: &[u8] =
    b"{\"boards\": [{\"key\": \"owner-a/45\", \"owner\": \"owner-a\", \"kind\": \"user\", \
          \"number\": 45, \"gh_config\": \"gh-x\", \"url\": \"https://host.example.com/u/45\", \
          \"sessions\": [\"pm-alpha\"]}]}";
const S01: &str = "local/owner-queue/sessions/S01.json";
const S01_BODY: &[u8] =
    b"{\"board\": {\"polled_at\": \"old\"}, \"name\": \"pm-alpha\", \"version\": 2}\n";

/// A stub `gh`: leaves `gh-called`, then answers the budget or one board page.
fn gh_stub(root: &Path) {
    let page = r#"{"data": {"rateLimit": {"cost": 1, "remaining": 4000}, "owner": {"projectV2": {"items": {"totalCount": 1, "pageInfo": {"hasNextPage": false, "endCursor": null}, "nodes": [{"id": "I1", "status": {"name": "Todo"}, "content": {"number": 7}}]}}}}}"#;
    let rate = r#"{"resources": {"graphql": {"remaining": 4000}}}"#;
    let stub = format!(
        "#!/bin/sh\n: > '{}'\nif [ \"$2\" = rate_limit ]; then printf '%s' '{rate}'; else printf '%s' '{page}'; fi\n",
        root.join("gh-called").display()
    );
    exec_stub::write_executable(&root.join("stubs/gh"), stub).expect("stub");
}

/// A live `board-feed --force` whose board table `lay` makes must stop with
/// exit 1 and one stderr line, with no gh call and no file changed.
fn live_board_table_is_refused(lay: impl Fn(&Path), says: &str) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let co = world(tmp.path());
    w(&co.join(S01), S01_BODY);
    gh_stub(tmp.path());
    lay(&co.join("local/rig.json"));
    let before = files(tmp.path());
    let out = run(&co, tmp.path(), Some("1"), &["board-feed", "--force"]);
    let err = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert_eq!(text(&out.stdout), "");
    assert_eq!(err.lines().count(), 1, "{err}");
    assert!(err.starts_with("board_feed: "), "{err}");
    assert!(err.contains(says), "{err}");
    // A gh call would leave `gh-called` here.
    assert_eq!(files(tmp.path()), before, "a refused run changed a file");
    // Without live mode the run ends as before: exit 0.
    let out = run(&co, tmp.path(), None, &["board-feed", "--force"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}

#[test]
fn a_live_board_feed_without_a_board_table_stops() {
    live_board_table_is_refused(|_| {}, "rig.json: missing, or it lists no boards");
}

#[test]
fn a_live_board_feed_with_an_unreadable_board_table_stops() {
    // A directory cannot be read as a file, not even by root.
    live_board_table_is_refused(
        |p| std::fs::create_dir(p).expect("mkdir"),
        "rig.json: cannot read: IsADirectoryError",
    );
}

#[test]
fn a_live_board_feed_with_a_malformed_board_table_stops() {
    live_board_table_is_refused(|p| w(p, b"{oops"), "rig.json: not valid JSON");
}

#[test]
fn a_live_board_feed_with_no_usable_boards_stops() {
    for (body, says) in [
        ("{}", "lists no boards"),
        ("{\"boards\": []}", "lists no boards"),
        ("{\"boards\": null}", "boards: must be a list of objects"),
        ("{\"boards\": [{}]}", "boards[0].key: is required"),
    ] {
        live_board_table_is_refused(|p| w(p, body.as_bytes()), says);
    }
}

#[test]
fn a_live_board_feed_with_a_valid_board_table_writes_the_session() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let co = world(tmp.path());
    w(&co.join(S01), S01_BODY);
    gh_stub(tmp.path());
    w(&co.join("local/rig.json"), RIG);
    let before = files(&co);
    let out = run(&co, tmp.path(), Some("1"), &["board-feed", "--force"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let after = files(&co);
    let doc: serde_json::Value = serde_json::from_slice(&after[S01]).expect("JSON");
    assert_eq!(doc["version"], 3, "{}", text(&out.stdout));
    assert_eq!(doc["board"]["counts"], serde_json::json!({"Todo": 1}));
    // Besides the record: only the store's lock and the board state.
    let changed: Vec<&str> = after
        .iter()
        .filter(|(k, v)| before.get(*k) != Some(*v))
        .map(|(k, _)| k.as_str())
        .collect();
    assert_eq!(
        changed,
        [
            "inbox/board-feed-state.json",
            "local/owner-queue/.lock",
            S01
        ]
    );
}

/// Damaged document files: cut off, empty, not an object, not UTF-8.
const DAMAGED: [&[u8]; 4] = [
    b"{\"name\": \"pm-alpha\", \"vers",
    b"",
    b"[1]\n",
    b"{\"name\": \"\xff\"}\n",
];

#[test]
fn a_damaged_account_record_is_reported_and_never_overwritten() {
    for body in DAMAGED {
        let tmp = tempfile::tempdir().expect("tempdir");
        let co = world(tmp.path());
        w(&co.join(ACCOUNT), body);
        let out = run(&co, tmp.path(), Some("1"), &["dashboard-feed"]);
        let err = text(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{err}");
        assert_eq!(std::fs::read(co.join(ACCOUNT)).expect("read"), body);
        assert!(
            err.starts_with("dashboard_feed: accounts not written ("),
            "{err}"
        );
        assert!(err.contains("ops-example-com.json"), "{err}");
    }
}

#[test]
fn a_damaged_session_record_is_reported_and_never_overwritten() {
    for body in DAMAGED {
        let tmp = tempfile::tempdir().expect("tempdir");
        let co = world(tmp.path());
        w(&co.join(S01), body);
        gh_stub(tmp.path());
        w(&co.join("local/rig.json"), RIG);
        let out = run(&co, tmp.path(), Some("1"), &["board-feed", "--force"]);
        let said = text(&out.stdout);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        assert_eq!(std::fs::read(co.join(S01)).expect("read"), body);
        assert!(said.contains("wrote=[] conflicts=[] errors=["), "{said}");
        assert!(said.contains("S01.json"), "{said}");
    }
}

#[test]
fn a_live_board_feed_keeps_the_fields_of_other_writers() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let co = world(tmp.path());
    let mut want = serde_json::json!({
        "board": {"polled_at": "old"}, "name": "pm-alpha", "version": 2,
        "usage": {"measured_at": "2026-11-27T11:00:00Z", "out_5h": 7},
        "note": "written by hand",
    });
    w(&co.join(S01), want.to_string().as_bytes());
    gh_stub(tmp.path());
    w(&co.join("local/rig.json"), RIG);
    let out = run(&co, tmp.path(), Some("1"), &["board-feed", "--force"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let got: serde_json::Value =
        serde_json::from_slice(&std::fs::read(co.join(S01)).expect("read")).expect("JSON");
    assert_eq!(got["board"]["counts"], serde_json::json!({"Todo": 1}));
    // Only `board` and `version` are this writer's.
    want["version"] = 3.into();
    want["board"] = got["board"].clone();
    assert_eq!(got, want);
}
