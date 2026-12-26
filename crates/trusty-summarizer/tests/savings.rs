//! #13629: each answer records its rows through `tm savings record`, the rows
//! of one session and document add up to one full read minus every answer,
//! and the answer is the same when `tm` is absent, broken or hanging.
//!
//! Every call runs the built binary with `PATH`, `HOME`, the cache and the
//! logs under a temp directory and a fake `tm` there, so no test reaches the
//! operator's `tm` or savings ledger.

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::Value;
use trusty_summarizer::savings::{SESSION_ENV, TM_TIMEOUT};
use trusty_summarizer::tokens::estimate_tokens;

const SESSION: &str = "0f8c1f7e-1111-4222-8333-444455556666";
/// In the document's text, title and file name; never in an argument or log.
const PRIVATE: &str = "zebrafish";
const COUNTED: &str = r#""usage":{"prompt_tokens":900,"completion_tokens":100,"cost":0.0125}"#;

struct Env {
    tmp: tempfile::TempDir,
}

impl Env {
    /// `usage` is the model reply's usage member; `tm` the fake's script.
    fn new(usage: &str, tm: Option<&str>) -> Env {
        let env = Env {
            tmp: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir(env.path("bin")).unwrap();
        let config = format!(
            "[summary]\nbackend = \"ep\"\n[read]\nfull_max_tokens = 50\n[cache]\ndir = \"{}\"\n\
             [backends.ep]\ntype = \"openai\"\nbase_url = \"{}\"\nmodel = \"m\"\n",
            env.path("cache").display(),
            endpoint(usage)
        );
        std::fs::write(env.path("config.toml"), config).unwrap();
        if let Some(body) = tm {
            env.install_tm(body, 0o755);
        }
        env
    }

    fn path(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }

    /// A fake `tm`: `$LOG` is its argument log, `$PIDS` its pid file.
    fn install_tm(&self, body: &str, mode: u32) {
        let tm = self.path("bin").join("tm");
        let script = format!(
            "#!/bin/sh\nLOG='{}'\nPIDS='{}'\n{body}\n",
            self.path("tm.log").display(),
            self.path("pids").display()
        );
        std::fs::write(&tm, script).unwrap();
        std::fs::set_permissions(&tm, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn document(&self, sections: usize) -> PathBuf {
        let mut text = String::new();
        for i in 1..=sections {
            text += &format!("# {PRIVATE} {i}\n\nThe {PRIVATE} answers frame {i} of it.\n\n");
        }
        let path = self.path(&format!("{PRIVATE}-{sections}.md"));
        std::fs::write(&path, text).unwrap();
        path
    }

    fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_trusty-summarizer"));
        c.env_clear()
            .env("HOME", self.path("home"))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("bin").display()),
            )
            .env("TRUSTY_SUMMARIZER_CONFIG", self.path("config.toml"))
            .env(
                "TRUSTY_SUMMARIZER_USAGE_LOG",
                self.path("logs").join("usage.jsonl"),
            )
            .env(SESSION_ENV, SESSION);
        c
    }

    /// Runs `open`; reads both pipes to their end, as `document_read` does.
    fn open(&self, args: &[&str], doc: &Path) -> (Value, Option<i32>, String) {
        let out = self.cmd().arg("open").args(args).arg(doc).output().unwrap();
        let v = serde_json::from_slice(&out.stdout).unwrap();
        let stderr = String::from_utf8(out.stderr).unwrap();
        (v, out.status.code(), stderr)
    }

    /// Runs `command args doc` as `session`; what it printed.
    fn printed(&self, session: &str, args: &[&str], doc: &Path) -> String {
        let mut c = self.cmd();
        let out = c.env(SESSION_ENV, session).args(args).arg(doc).output();
        let out = out.unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    /// The rows [`LEDGER_TM`] wrote, once `answers` recorders (one per
    /// recorded call) have started and every one has exited. Waiting on the
    /// processes makes the absence of a further row certain.
    fn ledger(&self, answers: usize) -> Vec<String> {
        let bound = Instant::now() + Duration::from_secs(60);
        loop {
            let pids: BTreeSet<String> = self.lines("pids").into_iter().collect();
            if pids.len() >= answers && !pids.iter().any(|p| alive(p)) {
                assert_eq!(pids.len(), answers, "{:?}", self.lines("tm.log"));
                return self.lines("keys/ledger");
            }
            assert!(
                Instant::now() < bound,
                "recorders: want {answers}, got {pids:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn lines(&self, name: &str) -> Vec<String> {
        let text = std::fs::read_to_string(self.path(name)).unwrap_or_default();
        text.lines().map(str::to_string).collect()
    }

    /// The first `n` lines of `name`, waiting for the detached recorder.
    fn wait_lines(&self, name: &str, n: usize) -> Vec<String> {
        let bound = Instant::now() + Duration::from_secs(60);
        loop {
            let lines = self.lines(name);
            if lines.len() >= n {
                return lines;
            }
            assert!(Instant::now() < bound, "{name}: want {n}, got {lines:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

const FAILURES: &str = "logs/savings-failures.jsonl";
/// Logs its arguments and says it wrote the row.
const LOGS_ARGS: &str = "echo \"$*\" >> \"$LOG\"; echo recorded";
/// tm's once-guard and replies: a read once per `read_id`, a build once per
/// `doc_version`; written rows go to `keys/ledger`. `$PPID` is the recorder.
const LEDGER_TM: &str = r#"
echo "$PPID" >> "$PIDS"
echo "$*" >> "$LOG"
KEYS="${LOG%/*}/keys"
mkdir -p "$KEYS"
case "$3" in read) want=--read-id= ;; *) want=--doc-version= ;; esac
for a in "$@"; do case "$a" in "$want"*) key="$3-${a#*=}" ;; esac; done
if mkdir "$KEYS/$key" 2>/dev/null; then
  echo "$*" >> "$KEYS/ledger"
  echo recorded
else
  echo "already recorded; nothing written"
fi"#;

/// Whether process `pid` exists.
fn alive(pid: &str) -> bool {
    // SAFETY: signal 0 only asks whether the process exists.
    unsafe { libc::kill(pid.parse().unwrap(), 0) == 0 }
}

fn count(rows: &[String], what: &str) -> usize {
    rows.iter().filter(|l| l.contains(what)).count()
}

fn num(row: &str, name: &str) -> i64 {
    flag(row, name).parse().unwrap()
}

/// The read rows' net, as tm folds it: full minus returned.
fn net(rows: &[String]) -> i64 {
    let reads = rows.iter().filter(|l| l.contains("record read"));
    reads
        .map(|l| num(l, "full-tokens") - num(l, "returned-tokens"))
        .sum()
}

fn tokens(printed: &str) -> i64 {
    estimate_tokens(printed) as i64
}

fn answer(printed: &str) -> Value {
    serde_json::from_str(printed).unwrap()
}

/// An OpenAI-compatible endpoint in this process.
fn endpoint(usage: &str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let usage = if usage.is_empty() {
        String::new()
    } else {
        format!(",{usage}")
    };
    let reply = format!(
        r#"{{"choices":[{{"message":{{"content":"A summary."}},"finish_reason":"stop"}}]{usage}}}"#
    );
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut len = 0;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
            }
            let _ = reader.read_exact(&mut vec![0; len]);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
        }
    });
    url
}

/// The value of `--name=` in a logged call.
fn flag<'a>(line: &'a str, name: &str) -> &'a str {
    let key = format!("--{name}=");
    line.split(' ')
        .find_map(|a| a.strip_prefix(key.as_str()))
        .unwrap_or_else(|| panic!("no {key} in {line}"))
}

/// The answer with its one timing field removed.
fn timeless(mut v: Value) -> Value {
    v.as_object_mut().unwrap().remove("elapsed_ms");
    v
}

/// The same first read of a large document under `tm`, and a healthy `tm`'s
/// answer for the same document bytes and path.
fn assert_same_answer(env: &Env) {
    let doc = env.document(12);
    let (got, code, stderr) = env.open(&[], &doc);
    assert_eq!((code, stderr.as_str()), (Some(0), ""));
    assert_eq!(got["form"], "summary");
    // The same call with no session never looks for tm: the plain answer.
    std::fs::remove_dir_all(env.path("cache")).unwrap();
    let plain = env
        .cmd()
        .env_remove(SESSION_ENV)
        .arg("open")
        .arg(&doc)
        .output()
        .unwrap();
    let plain: Value = serde_json::from_slice(&plain.stdout).unwrap();
    assert_eq!(timeless(got), timeless(plain));
}

#[test]
fn a_large_read_records_one_read_row_and_one_build_row() {
    let env = Env::new(COUNTED, Some(LOGS_ARGS));
    let (got, code, _) = env.open(&[], &env.document(12));
    assert_eq!((got["form"].as_str(), code), (Some("summary"), Some(0)));
    let hash = got["hash"].as_str().unwrap();
    let calls = env.wait_lines("tm.log", 2);
    assert_eq!(
        calls[0],
        format!(
            "savings record build --session-id={SESSION} --doc-version={hash} \
             --input-tokens=900 --output-tokens=100 --cost-usd=0.0125"
        )
    );
    let read = &calls[1];
    assert!(read.starts_with("savings record read "), "{read}");
    assert_eq!(flag(read, "session-id"), SESSION);
    assert_eq!(flag(read, "doc-version"), hash);
    assert_eq!(flag(read, "form"), "summary");
    assert_eq!(
        flag(read, "full-tokens"),
        got["tokens_est"].to_string().as_str()
    );
    let returned: u64 = flag(read, "returned-tokens").parse().unwrap();
    assert!(returned > 0);
    assert!(read.ends_with(" --estimated"), "{read}");
    // tm's id rule: 1-128 of A-Za-z0-9-_.: and never a path or text.
    for id in ["session-id", "read-id", "doc-version"] {
        let id = flag(read, id);
        let opaque = |c: char| c.is_ascii_alphanumeric() || "-_.:".contains(c);
        assert!(
            (1..=128).contains(&id.len()) && id.chars().all(opaque),
            "{id}"
        );
    }
    assert!(!calls.join("\n").contains(PRIVATE), "{calls:?}");
    assert!(env.lines(FAILURES).is_empty());
}

#[test]
fn a_cache_hit_records_no_second_build_row() {
    let env = Env::new(COUNTED, Some(LEDGER_TM));
    let doc = env.document(12);
    env.open(&[], &doc);
    env.open(&[], &doc);
    env.ledger(2);
    // The calls, not the ledger: tm's guard would hide a second build.
    let calls = env.lines("tm.log");
    assert_eq!(count(&calls, "record build"), 1, "{calls:?}");
    let versions: BTreeSet<&str> = calls.iter().map(|c| flag(c, "doc-version")).collect();
    assert_eq!(versions.len(), 1, "doc_version changed: {versions:?}");
}

/// Twelve reads at once: tm's guard gives one the baseline, and each of the
/// other eleven still costs what it returned, under an id of its own.
#[test]
fn concurrent_reads_take_one_baseline_and_keep_every_cost() {
    let env = Env::new(COUNTED, Some(LEDGER_TM));
    let doc = env.document(1);
    let children: Vec<_> = (0..12)
        .map(|_| {
            let mut c = env.cmd();
            c.arg("open").arg(&doc).stdout(std::process::Stdio::null());
            c.spawn().unwrap()
        })
        .collect();
    for mut c in children {
        assert!(c.wait().unwrap().success());
    }
    let rows = env.ledger(12);
    let ids: BTreeSet<&str> = rows.iter().map(|c| flag(c, "read-id")).collect();
    assert_eq!((rows.len(), ids.len()), (12, 12), "{rows:?}");
    assert_eq!(count(&rows, "--full-tokens=0 "), 11, "{rows:?}");
    let full = rows.iter().map(|r| num(r, "full-tokens")).max().unwrap();
    assert_eq!(net(&rows), full - 12 * full);
}

#[test]
fn a_small_read_is_one_row_that_saves_nothing() {
    let env = Env::new(COUNTED, Some(LOGS_ARGS));
    let (got, ..) = env.open(&[], &env.document(1));
    assert_eq!(got["form"], "full");
    let calls = env.wait_lines("tm.log", 1);
    assert_eq!(calls.len(), 1);
    assert_eq!(flag(&calls[0], "form"), "full");
    assert_eq!(
        flag(&calls[0], "full-tokens"),
        flag(&calls[0], "returned-tokens")
    );
}

/// The background child's answer reaches no agent: a build row, no read row.
#[test]
fn a_background_build_records_its_build_and_no_read() {
    let env = Env::new(COUNTED, Some(LEDGER_TM));
    let (got, ..) = env.open(&["--cached-only"], &env.document(12));
    assert_eq!(got["form"], "not_ready");
    // Two recorders, the read's and the child's, and both have exited.
    env.ledger(2);
    let calls = env.lines("tm.log");
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(count(&calls, "record build"), 1, "{calls:?}");
    assert_eq!(count(&calls, "--form=not_ready"), 1, "{calls:?}");
}

#[test]
fn not_ready_then_summary_is_one_baseline() {
    let env = Env::new(COUNTED, Some(LEDGER_TM));
    let doc = env.document(12);
    let open = ["open", "--cached-only"];
    let first = env.printed(SESSION, &open, &doc);
    env.ledger(2); // The read and the background build, so it is cached.
    let second = env.printed(SESSION, &open, &doc);
    let rows = env.ledger(3);
    assert_eq!(answer(&first)["form"], "not_ready");
    assert_eq!(answer(&second)["form"], "summary");
    let full = answer(&first)["tokens_est"].as_i64().unwrap();
    assert_eq!(net(&rows), full - tokens(&first) - tokens(&second));
    assert_eq!(
        count(&rows, &format!("--full-tokens={full} ")),
        1,
        "{rows:?}"
    );
}

/// The rule itself: summary, passages, find output and a repeated read of
/// one version, in one session, against one full read.
#[test]
fn summary_then_passages_net_one_baseline_minus_every_answer() {
    let env = Env::new(COUNTED, Some(LEDGER_TM));
    let doc = env.document(400);
    let calls: [&[&str]; 5] = [
        &["open"],
        &["read", "--lines", "1-300"],
        &["find", "--query", "answers frame"],
        &["read", "--lines", "5"],
        &["open"],
    ];
    let printed: Vec<String> = calls.map(|c| env.printed(SESSION, c, &doc)).into();
    let rows = env.ledger(5);
    let first = answer(&printed[0]);
    assert_eq!(first["form"], "summary");
    let full = first["tokens_est"].as_i64().unwrap();
    let received: i64 = printed.iter().map(|p| tokens(p)).sum();
    assert!(tokens(&printed[1]) > 500);
    assert_eq!(net(&rows), full - received, "{rows:?}");
    let passages: Vec<&String> = rows.iter().filter(|r| r.contains("=passage ")).collect();
    assert_eq!(passages.len(), 3, "{rows:?}");
    for p in passages {
        assert_eq!(num(p, "full-tokens"), 0);
        assert_eq!(flag(p, "doc-version"), first["hash"].as_str().unwrap());
    }
    let all = env.lines("tm.log").join("\n");
    assert!(!all.contains(PRIVATE) && !all.contains("frame"), "{all}");
    assert!(env.lines(FAILURES).is_empty());
}

#[test]
fn a_changed_document_and_another_session_each_take_a_baseline() {
    let env = Env::new(COUNTED, Some(LEDGER_TM));
    let doc = env.document(12);
    let mut received = 0;
    let mut full = 0;
    let mut open = |session: &str| {
        let printed = env.printed(session, &["open"], &doc);
        received += tokens(&printed);
        full += answer(&printed)["tokens_est"].as_i64().unwrap();
    };
    open(SESSION);
    open("another-session");
    let text = std::fs::read_to_string(&doc).unwrap();
    std::fs::write(&doc, text + "One more line.\n").unwrap();
    open(SESSION);
    // The same bytes at another path are the same document: no baseline.
    let copy = env.path("copy.md");
    std::fs::copy(&doc, &copy).unwrap();
    let again = env.printed(SESSION, &["open"], &copy);
    assert_eq!(net(&env.ledger(4)), full - received - tokens(&again));
}

/// Nobody can tell what the session would have read without the passage.
#[test]
fn a_passage_with_no_open_only_costs() {
    let env = Env::new(COUNTED, Some(LEDGER_TM));
    let doc = env.document(12);
    let passage = env.printed(SESSION, &["read", "--lines", "1-9"], &doc);
    assert_eq!(net(&env.ledger(1)), -tokens(&passage));
    // An open after it takes the one baseline.
    let opened = env.printed(SESSION, &["open"], &doc);
    let full = answer(&opened)["tokens_est"].as_i64().unwrap();
    let want = full - tokens(&passage) - tokens(&opened);
    assert_eq!(net(&env.ledger(2)), want);
}

#[test]
fn summarize_output_is_a_cost() {
    let env = Env::new(COUNTED, Some(LEDGER_TM));
    let doc = env.document(12);
    let args = ["summarize", "--no-warm"];
    let one = env.printed(SESSION, &args, &doc);
    let rows = env.ledger(1);
    assert_eq!((rows.len(), net(&rows)), (1, -tokens(&one)), "{rows:?}");
    let hash = answer(&one)["hash"].as_str().unwrap().to_string();
    assert_eq!(flag(&rows[0], "doc-version"), hash);
    // A batch is one row, under a version that is no document's.
    let second = env.document(13);
    let both = env.printed(
        SESSION,
        &[&args[..], &[doc.to_str().unwrap()]].concat(),
        &second,
    );
    let rows = env.ledger(2);
    assert_eq!(rows.len(), 2, "{rows:?}");
    let sum: i64 = both.lines().map(|l| tokens(&format!("{l}\n"))).sum();
    assert_eq!(net(&rows), -tokens(&one) - sum);
    assert!(!both.contains(flag(&rows[1], "doc-version")), "{rows:?}");
}

/// A tm that answers in other words: every answer costs, none hides one.
#[test]
fn an_unknown_reply_from_tm_only_lowers_the_net() {
    let env = Env::new(COUNTED, Some("echo \"$*\" >> \"$LOG\"; echo done"));
    let (got, ..) = env.open(&[], &env.document(1));
    let full = got["tokens_est"].as_i64().unwrap();
    let calls = env.wait_lines("tm.log", 2);
    assert_eq!(net(&calls), -full, "{calls:?}");
}

/// A background process of tm's keeps the stdout pipe open after tm exits.
#[test]
fn a_child_of_tm_that_holds_its_stdout_does_not_block_the_recorder() {
    let holds = LEDGER_TM.replacen('\n', "\nsleep 20 2>/dev/null &\n", 1);
    let env = Env::new(COUNTED, Some(&holds));
    let start = Instant::now();
    let (got, ..) = env.open(&[], &env.document(12));
    let full = got["tokens_est"].as_i64().unwrap();
    let rows = env.ledger(1);
    assert!(start.elapsed() < Duration::from_secs(15));
    assert_eq!(count(&rows, &format!("--full-tokens={full} ")), 1);
    assert_eq!(env.lines("tm.log").len(), 2, "tm's reply was not read");
}

#[test]
fn a_refused_or_failed_read_records_nothing() {
    let env = Env::new(COUNTED, Some(LOGS_ARGS));
    let elsewhere = env.path("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let doc = env.document(12);
    let (got, code, _) = env.open(&["--root", elsewhere.to_str().unwrap()], &doc);
    assert_eq!(
        (got["error"]["kind"].as_str(), code),
        (Some("outside_root"), Some(2))
    );
    let (_, code, _) = env.open(&[], &env.path("missing.md"));
    assert_eq!(code, Some(2));
    // A later good read is the only call: nothing was recorded before it.
    env.open(&[], &env.document(1));
    assert_eq!(env.wait_lines("tm.log", 1).len(), 1);
}

#[test]
fn with_no_session_nothing_is_recorded() {
    let env = Env::new(COUNTED, Some(LOGS_ARGS));
    let doc = env.document(1);
    for id in ["", "/srv/not an id"] {
        let out = env
            .cmd()
            .env(SESSION_ENV, id)
            .arg("open")
            .arg(&doc)
            .output();
        assert!(out.unwrap().status.success());
    }
    env.open(&[], &doc);
    let calls = env.wait_lines("tm.log", 1);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(flag(&calls[0], "session-id"), SESSION);
    assert!(env.lines(FAILURES).is_empty());
}

#[test]
fn with_no_tm_the_read_works_and_records_nothing() {
    let env = Env::new(COUNTED, None);
    assert_same_answer(&env);
    // Present but not executable is the same as absent.
    env.install_tm(LOGS_ARGS, 0o644);
    std::fs::remove_dir_all(env.path("cache")).unwrap();
    assert_same_answer(&env);
    assert!(env.lines("tm.log").is_empty());
    assert!(env.lines(FAILURES).is_empty(), "absence is not a failure");
}

#[test]
fn a_failing_tm_changes_nothing_and_leaves_one_log_line_per_call() {
    let noisy = format!("echo 'not json {PRIVATE}'; echo 'boom {PRIVATE}' >&2; exit 3");
    let env = Env::new(COUNTED, Some(&noisy));
    assert_same_answer(&env);
    // The read is tried with its baseline, then as a cost alone.
    let failures = env.wait_lines(FAILURES, 3);
    let rows: Vec<Value> = failures
        .iter()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let kinds: Vec<&Value> = rows.iter().map(|r| &r["row"]).collect();
    assert_eq!(kinds, ["build", "read", "read"]);
    assert!(rows.iter().all(|r| r["reason"] == "exit 3"), "{failures:?}");
    assert!(!failures.join("\n").contains(PRIVATE), "{failures:?}");
}

/// The read ends while `tm` still runs, and `tm` and its own child are gone
/// after the bound.
#[test]
fn a_hanging_tm_does_not_delay_the_read_and_is_killed() {
    let hang = "echo $$ >> \"$PIDS\"\nsleep 300 &\necho $! >> \"$PIDS\"\nwait";
    let env = Env::new(COUNTED, Some(hang));
    let start = Instant::now();
    let (got, code, stderr) = env.open(&[], &env.document(1));
    let took = start.elapsed();
    assert_eq!((got["form"].as_str(), code), (Some("full"), Some(0)));
    assert_eq!(stderr, "");
    assert!(took < TM_TIMEOUT, "the read waited for tm: {took:?}");
    // Both calls of the read hang: tm and its child, twice.
    let failures = env.wait_lines(FAILURES, 2);
    let pids = env.wait_lines("pids", 4);
    assert!(failures[0].contains("\"timeout\""), "{failures:?}");
    let bound = Instant::now() + Duration::from_secs(10);
    while pids.iter().any(|p| alive(p)) {
        assert!(Instant::now() < bound, "still running: {pids:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_build_of_unknown_cost_is_logged_and_not_recorded() {
    let env = Env::new("", Some(LOGS_ARGS));
    env.open(&[], &env.document(12));
    let calls = env.wait_lines("tm.log", 1);
    assert!(calls[0].starts_with("savings record read "), "{calls:?}");
    let failures = env.wait_lines(FAILURES, 1);
    assert!(failures[0].contains("cost_unknown"), "{failures:?}");
}

/// `read`, `find` and `summarize` answer the same, and at once, whatever tm
/// does; with no session they start nothing.
#[test]
fn a_bad_tm_changes_no_passage() {
    let hang = "echo $$ >> \"$PIDS\"\nexec sleep 300";
    let fail = "echo $$ >> \"$PIDS\"\nexit 3";
    let commands: [&[&str]; 3] = [
        &["read", "--lines", "1-9"],
        &["find", "--query", "answers frame"],
        &["summarize", "--no-warm"],
    ];
    let env = Env::new(COUNTED, None);
    let doc = env.document(12);
    let plain = commands.map(|c| {
        let mut cmd = env.cmd();
        cmd.env_remove(SESSION_ENV).args(c).arg(&doc);
        cmd.output().unwrap().stdout
    });
    let absent = commands.map(|c| env.printed(SESSION, c, &doc).into_bytes());
    assert_eq!(absent, plain);
    assert!(env.lines(FAILURES).is_empty(), "absence is not a failure");
    for (tm, reason) in [(fail, "exit 3"), (hang, "timeout")] {
        env.install_tm(tm, 0o755);
        let _ = std::fs::remove_file(env.path("pids"));
        let _ = std::fs::remove_file(env.path(FAILURES));
        let start = Instant::now();
        let got = commands.map(|c| env.printed(SESSION, c, &doc).into_bytes());
        assert!(start.elapsed() < TM_TIMEOUT, "an answer waited for tm");
        assert_eq!(got, plain);
        let failures = env.wait_lines(FAILURES, 3);
        assert_eq!(count(&failures, reason), 3, "{failures:?}");
        assert!(!env.lines("pids").iter().any(|p| alive(p)));
    }
}

/// `read | head`: the caller got part of it, and all of it is charged.
#[test]
fn an_answer_cut_by_a_closed_pipe_costs_and_takes_no_baseline() {
    let env = Env::new(COUNTED, Some(LEDGER_TM));
    let doc = env.document(12);
    let mut child = env
        .cmd()
        .arg("open")
        .arg(&doc)
        .stdin(std::process::Stdio::null())
        .stdout({
            // A pipe whose read end is already closed.
            let (_, write) = std::io::pipe().unwrap();
            write
        })
        .spawn()
        .unwrap();
    assert!(child.wait().unwrap().success());
    let rows = env.ledger(1);
    let read: Vec<&String> = rows.iter().filter(|r| r.contains("record read")).collect();
    assert_eq!(read.len(), 1, "{rows:?}");
    assert_eq!(num(read[0], "full-tokens"), 0);
    assert!(num(read[0], "returned-tokens") > 0);
}
