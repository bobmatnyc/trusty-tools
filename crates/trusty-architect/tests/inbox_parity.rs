//! #12288: the inbox goldens replay against the port.
//!
//! `fixtures/inbox/gen.py` ran `pm_cursor.py` / `pm_intake.py` step by step
//! (clock pinned per step), `notify-supervisor.sh` and
//! `install-notify-hook.sh` on temp copies. Message ids read `@N` (the Nth
//! entry of the message list), temp paths `ROOT`, hook stamps `TS`, the
//! receiver command `NOTIFY_CMD`. `source` names the Architect freeze commit
//! the scripts came from (P2 `0fbbc81eed`) and each script's blob id;
//! #12320: `pm_intake.py` and `pm_cursor.py` come from the bundled
//! `python/trusty-architect/scripts/` instead, and their entries name that
//! repo and commit.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use trusty_architect::FakeClock;
use trusty_architect::inbox::cli::{Options, run};
use trusty_architect::inbox::cursor::{Inbox, Message};
use trusty_architect::inbox::escalate::{DbCommandSync, SummarySync};
use trusty_architect::inbox::hook::{HookEnv, notify_supervisor};
use trusty_architect::inbox::install::install_hook;
use trusty_architect::profiles::{RunReply, Runner};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/inbox")
}

fn golden() -> Value {
    serde_json::from_str(&std::fs::read_to_string(fixtures().join("golden.json")).unwrap()).unwrap()
}

/// Why: a golden is parity evidence only against the script it came from;
/// the parity target is the Architect checkout at a phase freeze commit,
/// or the bundled copy for a script ported from it (#12320).
/// What: every `*.json` golden here carries `source` with a portable repo
/// label (no path), a 40-hex freeze sha, and one entry per script that ran,
/// covering the four scripts these tests replay; each entry names its own
/// portable repo label, 40-hex commit and blob id.
/// Test: this test.
#[test]
fn every_golden_records_its_source() {
    let hex40 = |v: &Value| {
        v.as_str()
            .is_some_and(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    let mut seen = 0;
    for e in std::fs::read_dir(fixtures()).unwrap() {
        let path = e.unwrap().path();
        if path.extension().is_none_or(|x| x != "json") {
            continue;
        }
        seen += 1;
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let src = &doc["source"];
        let label = src["repo"].as_str().unwrap_or_default();
        assert!(
            !label.is_empty() && !label.contains(['/', '\\', '~']),
            "{}: no portable source repo label: {src}",
            path.display()
        );
        assert!(
            hex40(&src["sha"]),
            "{}: no freeze sha: {src}",
            path.display()
        );
        let scripts = src["scripts"].as_object().cloned().unwrap_or_default();
        for want in [
            "scripts/pm_cursor.py",
            "scripts/pm_intake.py",
            "scripts/notify-supervisor.sh",
            "scripts/install-notify-hook.sh",
        ] {
            assert!(
                scripts.contains_key(want),
                "{}: {want} has no source",
                path.display()
            );
        }
        for (name, s) in &scripts {
            let repo = s["repo"].as_str().unwrap_or_default();
            assert!(
                !repo.is_empty() && !repo.contains(['/', '\\', '~']),
                "{name}: no portable repo label"
            );
            assert!(hex40(&s["sha"]), "{name}: no source commit");
            assert!(hex40(&s["blob"]), "{name}: no blob id");
        }
    }
    assert!(seen > 0, "no goldens found");
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let name = e.file_name();
        let dest = to.join(if name == "claude" {
            ".claude".into()
        } else {
            name
        });
        if e.file_type().unwrap().is_dir() {
            copy_tree(&e.path(), &dest);
        } else {
            std::fs::copy(e.path(), dest).unwrap();
        }
    }
}

/// The scripted `_dashboard_sync` of one `inject` step.
struct Scripted {
    replies: RefCell<Vec<Value>>,
    calls: RefCell<Vec<Value>>,
    ids: RefCell<Vec<String>>,
}

impl SummarySync for Scripted {
    fn sync(
        &self,
        item: Option<&str>,
        count: usize,
        oldest: Option<&Message>,
        _now: f64,
    ) -> Option<String> {
        let name = |id: &str| {
            self.ids
                .borrow()
                .iter()
                .position(|i| i == id)
                .map_or(id.to_owned(), |n| format!("@{n}"))
        };
        self.calls.borrow_mut().push(serde_json::json!([
            item,
            count,
            oldest.map(|m| name(&m.id))
        ]));
        let mut r = self.replies.borrow_mut();
        if r.is_empty() {
            None
        } else {
            r.remove(0).as_str().map(str::to_owned)
        }
    }
}

/// `len(text.splitlines())`: Python also breaks lines at `\x0b`, `\x0c`, `\x1c`-`\x1e`, `\x85`, U+2028 and U+2029.
fn py_line_count(text: &str) -> usize {
    let breaks = [
        '\n', '\r', '\u{0b}', '\u{0c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}',
        '\u{2029}',
    ];
    let t = text.replace("\r\n", "\n");
    let n = t.chars().filter(|c| breaks.contains(c)).count();
    if t.is_empty() || t.ends_with(&breaks[..]) {
        n
    } else {
        n + 1
    }
}

fn named(text: &str, ids: &[String], root: &str) -> String {
    let mut s = text.to_owned();
    for (n, id) in ids.iter().enumerate() {
        s = s.replace(id, &format!("@{n}"));
    }
    s.replace(root, "ROOT")
}

#[test]
fn inbox_cursor_matches_python_goldens() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let dir = PathBuf::from(&root).join("inbox");
    std::fs::create_dir_all(&dir).unwrap();
    for f in ["pm-messages.jsonl", "pm-acks.jsonl"] {
        std::fs::copy(fixtures().join(f), dir.join(f)).unwrap();
    }
    let inbox = Inbox { dir: dir.clone() };
    let environ = vec![(
        "ARCHITECT_INBOX_DIR".to_owned(),
        dir.to_string_lossy().into_owned(),
    )];
    let hook = |p: &Path| format!("NOTIFY_CMD {}", p.display());
    let mut failed = Vec::new();
    for (n, row) in golden()["ops"].as_array().unwrap().iter().enumerate() {
        let op = &row["op"];
        let now = op["now"].as_f64().unwrap_or(0.0);
        let ids: Vec<String> = inbox.messages().into_iter().map(|m| m.id).collect();
        let expand = |a: &str| {
            if a == "@last" {
                return ids.last().cloned().unwrap_or_default();
            }
            a.strip_prefix('@')
                .and_then(|k| k.parse::<usize>().ok())
                .and_then(|k| ids.get(k).cloned())
                .unwrap_or_else(|| a.to_owned())
        };
        let sync = Scripted {
            replies: RefCell::new(op["sync"].as_array().cloned().unwrap_or_default()),
            calls: RefCell::new(Vec::new()),
            ids: RefCell::new(ids.clone()),
        };
        // #12320: an op on a blocked inbox: its parent is a regular file.
        let environ = if op["inbox"] == "blocked" {
            let blocked = PathBuf::from(&root).join("blocked");
            std::fs::write(&blocked, "").unwrap();
            vec![(
                "ARCHITECT_INBOX_DIR".to_owned(),
                blocked.join("inbox").to_string_lossy().into_owned(),
            )]
        } else {
            environ.clone()
        };
        let opts = Options {
            checkout: None,
            environ,
            clock: Arc::new(FakeClock::new(now)),
            hook_command: &hook,
            sync: &sync,
        };
        let got = match op["op"].as_str().unwrap() {
            // #13477: `pm_intake.py ARGV` as a process; the exec shim hands ARGV to the binary unchanged.
            "cli" | "main" => {
                let argv: Vec<String> = op["argv"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|a| expand(a.as_str().unwrap()))
                    .collect();
                let out = run(&argv, &opts);
                // Named after the op, as gen.py does: a queued message is named too.
                let ids: Vec<String> = inbox.messages().into_iter().map(|m| m.id).collect();
                Some(
                    serde_json::json!({"stdout": named(&out.stdout, &ids, &root), "stderr": named(&out.stderr, &ids, &root), "code": out.code}),
                )
            }
            "inject" => {
                let out = run(&["inject".to_owned()], &opts);
                let block = out.stdout.strip_suffix('\n').map(|b| named(b, &ids, &root));
                Some(serde_json::json!({"block": block, "calls": sync.calls.borrow().clone()}))
            }
            "record_wake" => {
                inbox
                    .record_wake_result(op["result"].as_str().unwrap(), now)
                    .unwrap();
                None
            }
            "add_message" => {
                let mut f = std::fs::OpenOptions::new()
                    .append(true)
                    .open(dir.join("pm-messages.jsonl"))
                    .unwrap();
                std::io::Write::write_all(
                    &mut f,
                    format!("{}\n", op["raw"].as_str().unwrap()).as_bytes(),
                )
                .unwrap();
                None
            }
            _ => {
                let line = format!(
                    "{{\"id\": \"{}\", \"text\": \"r\"}}\n",
                    expand(op["id"].as_str().unwrap())
                );
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(dir.join("mcp-replies.jsonl"))
                    .unwrap();
                std::io::Write::write_all(&mut f, line.as_bytes()).unwrap();
                None
            }
        };
        if let Some(g) = got
            && g != row["got"]
        {
            failed.push(format!("op {n} {op}:\n  want {}\n  got  {g}", row["got"]));
        }
        let ids: Vec<String> = inbox.messages().into_iter().map(|m| m.id).collect();
        for (f, want) in row["files"].as_object().unwrap() {
            let p = dir.join(f);
            let got = if f == "pm-messages.jsonl" {
                std::fs::read_to_string(&p).map_or(Value::Null, |t| Value::from(py_line_count(&t)))
            } else {
                std::fs::read_to_string(&p)
                    .map_or(Value::Null, |t| Value::String(named(&t, &ids, &root)))
            };
            if &got != want {
                failed.push(format!(
                    "op {n} {op} file {f}:\n  want {want}\n  got  {got}"
                ));
            }
        }
    }
    assert!(
        failed.is_empty(),
        "{} mismatches:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

/// `pm_intake.py`'s own usage error: `sys.exit(str)`, which exits 1 (#13477).
const PY_USAGE_EXIT: i32 = 1;

/// Why: C1 of #13477. `pm_intake.py` with no verb, an unknown verb or a
/// `receipt` of the wrong arity exits 1 (`sys.exit(str)`), not argparse's 2,
/// and no caller depends on 2; the exec shim passes argv through unchanged,
/// so the binary must answer the same.
/// What: every recorded `main` op that printed the top-level usage line
/// exited [`PY_USAGE_EXIT`] in Python, and the port prints the same stderr,
/// nothing on stdout, and exits [`PY_USAGE_EXIT`]. `notify` (the script's
/// verb) reaches the `pm-notify` parser, whose argparse error exits 2.
/// Test: this test.
#[test]
fn pm_intake_top_level_usage_exits_1_like_python() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("inbox");
    std::fs::create_dir_all(&dir).unwrap();
    let hook = |p: &Path| format!("NOTIFY_CMD {}", p.display());
    let sync = Scripted {
        replies: RefCell::new(Vec::new()),
        calls: RefCell::new(Vec::new()),
        ids: RefCell::new(Vec::new()),
    };
    let opts = Options {
        checkout: None,
        environ: vec![(
            "ARCHITECT_INBOX_DIR".to_owned(),
            dir.to_string_lossy().into_owned(),
        )],
        clock: Arc::new(FakeClock::new(0.0)),
        hook_command: &hook,
        sync: &sync,
    };
    let mut usage_cases = 0;
    for row in golden()["ops"].as_array().unwrap() {
        let op = &row["op"];
        if op["op"] != "main" {
            continue;
        }
        let argv: Vec<String> = op["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap().to_owned())
            .collect();
        if argv.first().map(String::as_str) == Some("notify") {
            let out = run(&argv, &opts);
            assert_eq!(out.code, 2, "{argv:?}: {}", out.stderr);
            assert!(
                out.stderr.starts_with("usage: pm-notify.sh"),
                "{argv:?}: {}",
                out.stderr
            );
            continue;
        }
        let want = row["got"]["stderr"].as_str().unwrap();
        if !want.starts_with("usage: pm_intake.py notify") {
            continue;
        }
        usage_cases += 1;
        assert_eq!(row["got"]["code"], PY_USAGE_EXIT, "{argv:?}: golden");
        // An `@N` id is not expanded: the usage path never reads the inbox.
        let out = run(&argv, &opts);
        assert_eq!(
            (out.stdout.as_str(), out.stderr.as_str(), out.code),
            ("", want, PY_USAGE_EXIT),
            "{argv:?}"
        );
    }
    assert!(usage_cases >= 5, "only {usage_cases} usage goldens");
}

/// A dashboard-db stand-in: records each argv after the prefix, answers one reply.
struct Db {
    reply: (i32, String),
    calls: Mutex<Vec<Vec<String>>>,
}

impl Runner for Db {
    fn run(&self, argv: &[String], _env: Option<&[(String, String)]>, _t: Duration) -> RunReply {
        if let Ok(mut c) = self.calls.lock() {
            c.push(argv[1..].to_vec());
        }
        RunReply::Done {
            code: self.reply.0,
            stdout: self.reply.1.clone(),
            stderr: String::new(),
        }
    }
}

#[test]
fn summary_doc_matches_python_goldens() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("inbox");
    std::fs::create_dir_all(&dir).unwrap();
    let line = std::fs::read_to_string(fixtures().join("pm-messages.jsonl"))
        .unwrap()
        .lines()
        .find(|l| l.contains("tm-zeta-01"))
        .unwrap()
        .to_owned();
    let no_session = line.replace("\"session\": \"tm-zeta-01\", ", "\"session\": null, ");
    std::fs::write(
        dir.join("pm-messages.jsonl"),
        format!("{line}\n{no_session}\n"),
    )
    .unwrap();
    let msgs = Inbox { dir }.messages();
    let (zeta, bare) = (&msgs[0], &msgs[1]);
    // 2026-11-30T12:34:56Z, the golden's pinned iso().
    let now = 1_796_042_096.0;
    for case in golden()["summary"].as_array().unwrap() {
        let reply = case["reply"].as_array().unwrap();
        let db = Db {
            reply: (
                reply[0].as_i64().unwrap() as i32,
                reply[1].as_str().unwrap().to_owned(),
            ),
            calls: Mutex::new(Vec::new()),
        };
        let free = case["free"].as_u64().unwrap() as usize;
        let free_ids = move || Some(free);
        let warned = Mutex::new(String::new());
        let warn = |m: &str| warned.lock().unwrap().push_str(&format!("{m}\n"));
        let sync = DbCommandSync {
            prefix: vec!["dashboard-db".into()],
            free_ids: &free_ids,
            runner: &db,
            architect: "tm-architect".into(),
            warn: &warn,
        };
        let oldest = match (
            case["oldest"].is_null(),
            case["oldest_session_none"].as_bool().unwrap(),
        ) {
            (true, _) => None,
            (false, false) => Some(zeta),
            (false, true) => Some(bare),
        };
        let got = sync.sync(
            case["sid"].as_str(),
            case["count"].as_u64().unwrap() as usize,
            oldest,
            now,
        );
        assert_eq!(got.as_deref(), case["got"].as_str(), "{case}");
        let calls: Vec<Vec<String>> = db
            .calls
            .into_inner()
            .unwrap()
            .into_iter()
            .map(|c| {
                c.into_iter()
                    .map(|a| a.replace(&bare.id, &zeta.id))
                    .collect()
            })
            .collect();
        assert_eq!(serde_json::json!(calls), case["calls"], "{case}");
        assert_eq!(
            warned.into_inner().unwrap(),
            case["stderr"].as_str().unwrap(),
            "{case}"
        );
    }
}

fn fake_tmux(args: &[&str]) -> Option<String> {
    let all = args.join(" ");
    Some(
        if all.contains("-t") {
            "fleet-sess\n"
        } else if all.contains("pane_id") {
            "%9\n"
        } else {
            "client-sess\n"
        }
        .to_owned(),
    )
}

#[test]
fn notify_supervisor_matches_the_shell_goldens() {
    let tmp = tempfile::tempdir().unwrap();
    for case in golden()["hook"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let inbox = tmp.path().join(format!("hook-{name}"));
        let mut env: Vec<(String, String)> = case["env"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
            .collect();
        let has_tmux = !env.iter().any(|(k, _)| k == "NO_TMUX");
        env.push((
            "ARCHITECT_INBOX_DIR".into(),
            inbox.to_string_lossy().into_owned(),
        ));
        let lookup = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let h = HookEnv {
            env: &lookup,
            inbox: None,
            now: 1_796_040_000.0,
            has_tmux,
            tmux: &fake_tmux,
        };
        notify_supervisor(case["payload"].as_str().unwrap().as_bytes(), &h);
        let got = std::fs::read_to_string(inbox.join("events.jsonl"))
            .ok()
            .map(|t| t.replace("\"ts\":\"2026-11-30T12:00:00Z\"", "\"ts\":\"TS\""));
        assert_eq!(got.as_deref(), case["events"].as_str(), "hook case {name}");
    }
}

/// Spawns `cmd` with all three streams piped, writes `payload` to its stdin,
/// and returns its output and the wall time from spawn to exit.
// #12510: the hook and the shell baseline both run through this, so the two
// timings pay the same spawn, pipe and wait cost.
fn timed(mut cmd: std::process::Command, payload: &[u8]) -> (std::process::Output, Duration) {
    let start = Instant::now();
    let mut child = cmd
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), payload).unwrap();
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    (out, start.elapsed())
}

fn hook_bin(payload: &[u8], inbox: &Path) -> (std::process::Output, Duration) {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_trusty-architect-inbox"));
    cmd.args(["notify-supervisor", "--inbox"])
        .arg(inbox)
        .env_remove("ARCHITECT_INBOX_DIR")
        .env_remove("SUPERVISOR_INBOX_DIR")
        .env_remove("TMUX")
        .env_remove("TMUX_PANE");
    timed(cmd, payload)
}

#[test]
fn notify_supervisor_fails_open_on_malformed_input() {
    let tmp = tempfile::tempdir().unwrap();
    let inbox = tmp.path().join("inbox");
    for payload in [
        &b"not json"[..],
        b"{\"cwd\": 5}",
        b"[1, 2",
        b"",
        b"\xff\xfe{",
        b"{\"message\": {\"a\": 1}}",
    ] {
        let (out, _) = hook_bin(payload, &inbox);
        assert_eq!(out.status.code(), Some(0), "{payload:?}");
        assert!(
            out.stdout.is_empty() && out.stderr.is_empty(),
            "{payload:?}"
        );
    }
    assert!(!inbox.join("events.jsonl").exists());
    // An inbox that cannot be created still exits 0, silently.
    let (out, _) = hook_bin(b"{\"message\": \"m\"}", Path::new("/dev/null/inbox"));
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty() && out.stderr.is_empty());
    let (out, _) = hook_bin(b"{\"message\": \"m\"}", &inbox);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        std::fs::read_to_string(inbox.join("events.jsonl"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

/// Longest any single hook round may take.
// #12510: a round that waits out the hook's 3 s stdin bound takes at least
// 3 s, so it trips this. A healthy round costs a few milliseconds even under
// full-suite load (7 ms median in #12510's failing run), so 1 s leaves over
// 100x headroom for a loaded machine.
const HOOK_ROUND_CEILING: Duration = Duration::from_secs(1);

/// Why: #12034 AC3 requires the hook's latency to stay under the shell start
/// it replaced, and the hook runs on every notification, so no round may
/// block, such as by waiting out the 3 s stdin bound.
/// What: runs the hook once untimed, then the hook and a bash start-plus-read
/// interleaved, 15 rounds, through one harness. Load only adds wall time, so
/// each side's fastest round is its cost with the least load in it: the
/// hook's fastest must be under the shell's fastest. Every hook round must
/// also be under `HOOK_ROUND_CEILING`.
// #12510: was a strict `<` between the two medians. Both sides cost a few
// milliseconds, so other tests sharing the CPU decided the order. The
// fastest-round compare removes that load, so it grants no margin; the
// per-round ceiling catches a hook that is slow in only some rounds.
#[test]
fn notify_supervisor_starts_faster_than_a_shell() {
    let tmp = tempfile::tempdir().unwrap();
    let inbox = tmp.path().join("inbox");
    let payload = b"{\"session_id\":\"s\",\"cwd\":\"/w/p\",\"message\":\"m\"}";
    // #12510: macOS scans a new executable on its first launch; keep that
    // one-time cost out of the timed rounds.
    hook_bin(payload, &inbox);
    let (mut bin, mut shell) = (Duration::MAX, Duration::MAX);
    for round in 0..15 {
        let took = hook_bin(payload, &inbox).1;
        assert!(
            took < HOOK_ROUND_CEILING,
            "hook round {round} took {took:?}, over the {HOOK_ROUND_CEILING:?} ceiling"
        );
        bin = bin.min(took);
        let mut sh = std::process::Command::new("/bin/bash");
        sh.args(["-c", "payload=\"$(cat)\"; [ -n \"$payload\" ]"]);
        shell = shell.min(timed(sh, payload).1);
    }
    eprintln!("notify-supervisor fastest {bin:?}; bash start plus read fastest {shell:?}");
    assert!(
        bin < shell,
        "hook's fastest run {bin:?} is not under the shell's fastest {shell:?}"
    );
}

#[test]
fn install_hook_matches_the_shell_goldens() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap().join("projects");
    copy_tree(&fixtures().join("projects"), &root);
    let shown = root.to_string_lossy().into_owned();
    for case in golden()["install"].as_array().unwrap() {
        let mut args: Vec<String> = case["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap().to_owned())
            .collect();
        if let Some(first) = args.first_mut().filter(|a| !a.is_empty()) {
            *first = root.join(&*first).to_string_lossy().into_owned();
        }
        let out = install_hook(&args, "NOTIFY_CMD", "install-hook");
        assert_eq!(
            out.code as i64,
            case["code"].as_i64().unwrap(),
            "{args:?}: {}",
            out.stderr
        );
        assert_eq!(
            out.stdout.replace(&shown, "ROOT"),
            case["stdout"].as_str().unwrap(),
            "{args:?}"
        );
        let usage = args.first().is_none_or(String::is_empty);
        if out.code != 0 && !usage {
            let want: Vec<&str> = case["stderr"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s.as_str().unwrap())
                .collect();
            assert_eq!(
                out.stderr.replace(&shown, "ROOT").trim_end(),
                want.join("\n"),
                "{args:?}"
            );
        }
        let name = case["args"]
            .get(0)
            .and_then(Value::as_str)
            .filter(|a| !a.is_empty());
        let body = name
            .and_then(|n| std::fs::read_to_string(root.join(n).join(".claude/settings.json")).ok());
        assert_eq!(body.as_deref(), case["settings"].as_str(), "{args:?}");
    }
}
