//! #13629: `open` records its rows through `tm savings record`, and gives the
//! same answer when `tm` is absent, broken or hanging.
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
const LOGS_ARGS: &str = "echo \"$*\" >> \"$LOG\"";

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
    let env = Env::new(COUNTED, Some(LOGS_ARGS));
    let doc = env.document(12);
    env.open(&[], &doc);
    env.wait_lines("tm.log", 2);
    env.open(&[], &doc);
    // A build is sent before its read, so a second one would be here by now.
    let calls = env.wait_lines("tm.log", 3);
    let kinds: Vec<&str> = calls.iter().map(|l| l.split(' ').nth(2).unwrap()).collect();
    assert_eq!(kinds, ["build", "read", "read"], "{calls:?}");
    let versions: BTreeSet<&str> = calls.iter().map(|c| flag(c, "doc-version")).collect();
    assert_eq!(versions.len(), 1, "doc_version changed: {versions:?}");
}

/// tm drops a repeated `read_id` whatever session sent it, so two reader
/// processes must never share one.
#[test]
fn read_ids_differ_across_processes() {
    let env = Env::new(COUNTED, Some(LOGS_ARGS));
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
    let calls = env.wait_lines("tm.log", 12);
    let ids: BTreeSet<&str> = calls.iter().map(|c| flag(c, "read-id")).collect();
    assert_eq!(ids.len(), 12, "{calls:?}");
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
    let env = Env::new(COUNTED, Some(LOGS_ARGS));
    let doc = env.document(12);
    let (got, ..) = env.open(&["--cached-only"], &doc);
    assert_eq!(got["form"], "not_ready");
    env.wait_lines("tm.log", 2);
    let (got, ..) = env.open(&["--cached-only"], &doc);
    assert_eq!(got["form"], "summary");
    let calls = env.wait_lines("tm.log", 3);
    let count = |k: &str| calls.iter().filter(|l| l.contains(k)).count();
    assert_eq!(count("record build"), 1, "{calls:?}");
    assert_eq!(count("--form=not_ready"), 1, "{calls:?}");
    assert_eq!(count("--form=summary"), 1, "{calls:?}");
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
fn a_failing_tm_changes_nothing_and_leaves_one_log_line_per_row() {
    let noisy = format!("echo 'not json {PRIVATE}'; echo 'boom {PRIVATE}' >&2; exit 3");
    let env = Env::new(COUNTED, Some(&noisy));
    assert_same_answer(&env);
    let failures = env.wait_lines(FAILURES, 2);
    let rows: Vec<Value> = failures
        .iter()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        (&rows[0]["row"], &rows[1]["row"]),
        (&"build".into(), &"read".into())
    );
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
    let pids = env.wait_lines("pids", 2);
    let failures = env.wait_lines(FAILURES, 1);
    assert!(failures[0].contains("\"timeout\""), "{failures:?}");
    let bound = Instant::now() + Duration::from_secs(10);
    // SAFETY: signal 0 only asks whether the process exists.
    while pids
        .iter()
        .any(|p| unsafe { libc::kill(p.parse().unwrap(), 0) } == 0)
    {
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
