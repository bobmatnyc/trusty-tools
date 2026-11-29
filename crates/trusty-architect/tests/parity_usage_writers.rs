//! #12030 P3c3 parity: `usage.py`'s writers, `invalidate_row` and `main`,
//! against `tests/fixtures/9801/invalidate.jsonl` and `cli.jsonl`, written
//! by the prototype's Python (`regen_9801.py`).
//!
//! What: every `invalidate` case of `corpus_9801.json` runs over a ledger of
//! the case's bytes and must leave the golden's bytes and count; every `cli`
//! case runs [`cli::run`] with `now_utc()` fixed at `cli_now` and must give
//! the golden's exit code, stdout, stderr and ledger bytes. The Fail-Open
//! tests hold the ledger lock or make the directory read-only and require an
//! error, unchanged bytes and no success report. Every test writes only
//! under its own temp dir.

use std::fs::{self, File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use serde_json::{Value, json};
use trusty_architect::poller::Config;
use trusty_architect::poller::steps::usage::{
    LedgerRecord, UsageError, UsagePaths, UtcTime, append_ledger, cli, invalidate_row,
    ledger_lock_path,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/9801")
        .join(name)
}

fn corpus() -> TestResult<Value> {
    Ok(serde_json::from_str(&fs::read_to_string(fixture(
        "corpus_9801.json",
    ))?)?)
}

fn golden(name: &str) -> TestResult<Vec<(String, Value)>> {
    let mut out = Vec::new();
    for line in fs::read_to_string(fixture(name))?.lines() {
        let v: Value = serde_json::from_str(line)?;
        out.push((v[0].as_str().unwrap_or_default().to_owned(), v[1].clone()));
    }
    Ok(out)
}

fn ruling(case: &str) -> TestResult<Value> {
    for line in fs::read_to_string(fixture("rulings.jsonl"))?.lines() {
        let v: Value = serde_json::from_str(line)?;
        if v["case"] == case {
            return Ok(v["prototype"].clone());
        }
    }
    Err(format!("no ruling {case}").into())
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn read_or_null(path: &Path) -> TestResult<Value> {
    Ok(match fs::read(path) {
        Ok(b) => Value::String(String::from_utf8(b)?),
        Err(_) => Value::Null,
    })
}

fn put_ledger(path: &Path, text: &Value) -> TestResult {
    if let Some(t) = text.as_str() {
        fs::write(path, t)?;
    }
    Ok(())
}

/// `invalidate_row` over one case: the golden's shape.
fn run_invalidate(dir: &Path, case: &Value) -> TestResult<Value> {
    let ledger = dir.join("ledger.jsonl");
    let _ = fs::remove_file(&ledger);
    put_ledger(&ledger, &case["ledger"])?;
    let got = invalidate_row(
        &ledger,
        s(&case["ts"]),
        s(&case["account"]),
        s(&case["reason"]),
    );
    let mut out = match got {
        Ok(n) => json!({ "ok": n }),
        Err(e) => json!({ "raises": e.to_string() }),
    };
    out["ledger"] = read_or_null(&ledger)?;
    let tmp_left = fs::read_dir(dir)?
        .filter_map(Result::ok)
        .any(|e| e.file_name().to_string_lossy().contains(".tmp"));
    out["tmp_left"] = tmp_left.into();
    Ok(out)
}

fn same_raise(got: &mut Value, want: &Value) {
    if want.get("raises").is_some() && got.get("raises").is_some() {
        got["raises"] = want["raises"].clone();
    }
}

#[test]
fn invalidate_row_matches_python_goldens() -> TestResult {
    let c = corpus()?;
    let cases = c["invalidate"].as_array().ok_or("no invalidate cases")?;
    let want = golden("invalidate.jsonl")?;
    assert_eq!(cases.len(), want.len());
    for (case, (name, golden)) in cases.iter().zip(&want) {
        assert_eq!(s(&case["name"]), name);
        let dir = tempfile::tempdir()?;
        let mut got = run_invalidate(dir.path(), case)?;
        same_raise(&mut got, golden);
        assert_eq!(got, *golden, "{name}");
    }
    Ok(())
}

/// Ruling `invalidate_splits_lines_as_read_ledger`: the prototype breaks a
/// row holding U+2028 or U+0085 into two lines; the port keeps it.
#[test]
fn invalidate_keeps_a_row_holding_a_line_separator() -> TestResult {
    let c = corpus()?;
    let case = &c["invalidate_line_separator"];
    let proto = ruling("invalidate_row:line_separator")?;
    let dir = tempfile::tempdir()?;
    let got = run_invalidate(dir.path(), case)?;
    assert_eq!(got["ok"], proto["ok"]);
    let input = s(&case["ledger"]);
    let kept = input.lines().next().ok_or("no first row")?;
    assert!(kept.contains('\u{2028}') && kept.contains('\u{85}'));
    assert!(s(&got["ledger"]).starts_with(&format!("{kept}\n")));
    assert!(
        !s(&proto["ledger"]).contains('\u{2028}'),
        "the prototype splits the row"
    );
    assert_eq!(s(&got["ledger"]).lines().count(), 2);
    Ok(())
}

/// The temp dir laid out as `regen_9801.py`'s scratch: ledger, claude.json
/// and the cache with its mtime `age` seconds before `now`.
fn cli_paths(dir: &Path, case: &Value, now: f64) -> TestResult<UsagePaths> {
    let paths = UsagePaths {
        ledger: dir.join("ledger.jsonl"),
        cache: dir.join("cache.json"),
        claude_json: dir.join("claude.json"),
        probe_script: dir.join("usage-probe.sh"),
        probe_log: dir.join("usage-probe.log"),
    };
    put_ledger(&paths.ledger, &case["ledger"])?;
    if let Some(t) = case["claude"].as_str() {
        fs::write(&paths.claude_json, t)?;
    }
    if let Some(t) = case["cache"]["text"].as_str() {
        fs::write(&paths.cache, t)?;
        let age = case["cache"]["age"].as_f64().ok_or("cache age")?;
        let when = UNIX_EPOCH + Duration::from_secs_f64(now - age);
        File::options()
            .write(true)
            .open(&paths.cache)?
            .set_modified(when)?;
    }
    Ok(paths)
}

fn run_cli(case: &Value, now_iso: &str) -> TestResult<Value> {
    let now = UtcTime::parse_iso(now_iso)?;
    let dir = tempfile::tempdir()?;
    let paths = cli_paths(dir.path(), case, now.timestamp())?;
    let args: Vec<String> = case["argv"]
        .as_array()
        .ok_or("argv")?
        .iter()
        .map(|a| s(a).to_owned())
        .collect();
    let mut stdin = s(&case["stdin"]).as_bytes();
    let out = cli::run(&args, &mut stdin, &paths, now);
    let scratch = dir.path().to_string_lossy().into_owned();
    Ok(json!({
        "code": out.code,
        "stdout": out.stdout,
        "stderr": out.stderr.replace(&scratch, "<scratch>"),
        "ledger": read_or_null(&paths.ledger)?,
    }))
}

#[test]
fn cli_matches_python_goldens() -> TestResult {
    let c = corpus()?;
    let cases = c["cli"].as_array().ok_or("no cli cases")?;
    let now = s(&c["cli_now"]);
    let want = golden("cli.jsonl")?;
    assert_eq!(cases.len(), want.len());
    for (case, (name, golden)) in cases.iter().zip(&want) {
        assert_eq!(s(&case["name"]), name);
        let mut got = run_cli(case, now)?;
        let mut golden = golden.clone();
        if let Some(class) = golden.as_object_mut().and_then(|g| g.remove("raises")) {
            // The traceback's last line: the class always, the message too
            // for an OSError (both name the same file).
            let class = s(&class).to_owned();
            if class != "FileNotFoundError" {
                let line = s(&got["stderr"]).to_owned();
                assert!(line.starts_with(&format!("{class}: ")), "{name}: {line}");
                got["stderr"] = golden["stderr"].clone();
            }
        }
        assert_eq!(got, golden, "{name}");
    }
    Ok(())
}

/// Ruling `repr_keeps_non_printable_non_ascii`: the refusal's `repr` of a
/// label holding U+3000 keeps the character where Python escapes it; the
/// exit code, stdout and ledger are the prototype's.
#[test]
fn ingest_refusal_keeps_a_non_printable_label_character() -> TestResult {
    let c = corpus()?;
    let proto = ruling("main:ingest_unicode_space_account")?;
    let got = run_cli(&c["cli_repr"], s(&c["cli_now"]))?;
    for key in ["code", "stdout", "ledger"] {
        assert_eq!(got[key], proto[key], "{key}");
    }
    assert!(s(&proto["stderr"]).contains("'a\\u3000b@example.com'"));
    assert!(s(&got["stderr"]).contains("'a\u{3000}b@example.com'"));
    Ok(())
}

/// An exclusive `flock` on the ledger lock, as another writer holds it.
fn hold_lock(ledger: &Path) -> TestResult<File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(ledger_lock_path(ledger))?;
    // SAFETY: the fd is open for the life of `file`.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(file)
}

const ROW: &str =
    "{\"ts\": \"2026-11-25T23:54:29Z\", \"account\": \"b@example.com\", \"pctwk\": 84}\n";

/// Fail-Open Check: a held lock is an error, and the ledger keeps its bytes.
#[test]
fn invalidate_refuses_while_the_ledger_lock_is_held() -> TestResult {
    let dir = tempfile::tempdir()?;
    let ledger = dir.path().join("ledger.jsonl");
    fs::write(&ledger, ROW)?;
    let _held = hold_lock(&ledger)?;
    let got = invalidate_row(&ledger, "2026-11-25T23:54:29Z", "b@example.com", "old");
    assert!(matches!(got, Err(UsageError::Store(_))), "{got:?}");
    assert_eq!(fs::read_to_string(&ledger)?, ROW);
    Ok(())
}

/// Fail-Open Check: the temp file cannot be created in a read-only
/// directory; the error propagates and the ledger keeps its bytes.
#[test]
fn invalidate_in_a_read_only_directory_leaves_the_ledger() -> TestResult {
    let dir = tempfile::tempdir()?;
    let sub = dir.path().join("usage");
    fs::create_dir(&sub)?;
    let ledger = sub.join("ledger.jsonl");
    fs::write(&ledger, ROW)?;
    File::create(ledger_lock_path(&ledger))?;
    fs::set_permissions(&sub, fs::Permissions::from_mode(0o555))?;
    let got = invalidate_row(&ledger, "2026-11-25T23:54:29Z", "b@example.com", "old");
    fs::set_permissions(&sub, fs::Permissions::from_mode(0o755))?;
    assert!(matches!(got, Err(UsageError::Store(_))), "{got:?}");
    assert_eq!(fs::read_to_string(&ledger)?, ROW);
    assert_eq!(fs::read_dir(&sub)?.count(), 2, "no temp file left");
    Ok(())
}

fn record() -> LedgerRecord {
    LedgerRecord {
        ts: "2026-10-07T16:20:00Z".into(),
        account: "a@example.com".into(),
        pct5h: Value::Null,
        reset5h: None,
        pctwk: json!(84),
        resetwk: None,
        weekly_models: serde_json::Map::new(),
        source: "usage-cmd".into(),
    }
}

/// Fail-Open Check: an append under a held lock is an error and writes
/// nothing; once the lock is free the same append lands.
#[test]
fn append_refuses_while_the_ledger_lock_is_held() -> TestResult {
    let dir = tempfile::tempdir()?;
    let ledger = dir.path().join("ledger.jsonl");
    fs::write(&ledger, ROW)?;
    let held = hold_lock(&ledger)?;
    let got = append_ledger(&ledger, &record());
    assert!(matches!(got, Err(UsageError::Store(_))), "{got:?}");
    assert_eq!(fs::read_to_string(&ledger)?, ROW);
    drop(held);
    append_ledger(&ledger, &record())?;
    assert_eq!(fs::read_to_string(&ledger)?.lines().count(), 2);
    Ok(())
}

/// Fail-Open Check through the CLI: with the lock held, `ingest`, `sample`
/// and `invalidate` exit 1, print no record or count, and write nothing.
#[test]
fn cli_write_failures_report_nothing_written() -> TestResult {
    let c = corpus()?;
    let now = s(&c["cli_now"]);
    let by_name = |n: &str| {
        c["cli"]
            .as_array()
            .and_then(|a| a.iter().find(|x| x["name"] == n))
            .cloned()
            .ok_or(format!("no cli case {n}"))
    };
    for name in [
        "ingest_appends_to_ledger",
        "sample_appends_to_ledger",
        "invalidate_marks",
    ] {
        let case = by_name(name)?;
        let nowt = UtcTime::parse_iso(now)?;
        let dir = tempfile::tempdir()?;
        let paths = cli_paths(dir.path(), &case, nowt.timestamp())?;
        let before = fs::read(&paths.ledger)?;
        let _held = hold_lock(&paths.ledger)?;
        let args: Vec<String> = case["argv"]
            .as_array()
            .ok_or("argv")?
            .iter()
            .map(|a| s(a).to_owned())
            .collect();
        let mut stdin = s(&case["stdin"]).as_bytes();
        let out = cli::run(&args, &mut stdin, &paths, nowt);
        assert_eq!(out.code, 1, "{name}: {out:?}");
        assert_eq!(out.stdout, "", "{name}");
        assert!(
            out.stderr.starts_with("OSError: usage ledger"),
            "{name}: {}",
            out.stderr
        );
        assert_eq!(fs::read(&paths.ledger)?, before, "{name}");
    }
    Ok(())
}

/// The poller's `Config` and the CLI's `UsagePaths::from_env` agree.
#[test]
fn poller_and_cli_read_the_same_usage_paths() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("arch");
    let home = dir.path().join("home");
    let vars = [
        (
            "SUPERVISOR_INBOX_DIR",
            dir.path().join("in").to_string_lossy().into_owned(),
        ),
        ("USAGE_LEDGER", String::new()),
        (
            "CLAUDE_CONFIG_DIR",
            dir.path().join("cc").to_string_lossy().into_owned(),
        ),
    ];
    let get = |k: &str| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
    let cli_paths = UsagePaths::from_env(&root, &home, &get)?;
    let config = Config::from_env(&root, &home, &get)?;
    assert_eq!(cli_paths, config.usage);
    assert_eq!(cli_paths.ledger, root.join("local/usage/ledger.jsonl"));
    assert_eq!(cli_paths.cache, dir.path().join("in/statusline-usage.json"));
    assert_eq!(cli_paths.claude_json, dir.path().join("cc/.claude.json"));
    Ok(())
}

/// The shipped binary: `invalidate` marks the row (exit 0), a second run
/// finds none (exit 1), and with no checkout it refuses and writes nothing.
#[test]
fn shipped_usage_invalidate_marks_the_row_and_exits_by_count() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("arch");
    fs::create_dir_all(&root)?;
    fs::write(root.join("ARCHITECT.md"), "synthetic\n")?;
    let ledger = dir.path().join("ledger.jsonl");
    fs::write(&ledger, ROW)?;
    let run = |cwd: &Path| {
        std::process::Command::new(env!("CARGO_BIN_EXE_trusty-architect-usage"))
            .args(["invalidate", "--ts", "2026-11-25T23:54:29Z"])
            .args(["--account", "b@example.com", "--reason", "old meter"])
            .current_dir(cwd)
            .env_clear()
            .env("HOME", dir.path().join("home"))
            .env("USAGE_LEDGER", &ledger)
            .env("USAGE_CLAUDE_JSON", dir.path().join("claude.json"))
            .output()
    };
    let first = run(&root)?;
    assert_eq!(String::from_utf8(first.stdout)?, "invalidated 1 row(s)\n");
    assert_eq!(first.status.code(), Some(0));
    let marked = fs::read_to_string(&ledger)?;
    assert!(marked.ends_with("\"invalid\": true, \"invalid_reason\": \"old meter\"}\n"));
    let second = run(&root)?;
    assert_eq!(String::from_utf8(second.stdout)?, "invalidated 0 row(s)\n");
    assert_eq!(second.status.code(), Some(1));
    let outside = dir.path().join("elsewhere");
    fs::create_dir_all(&outside)?;
    let refused = run(&outside)?;
    assert_eq!(refused.status.code(), Some(1));
    assert_eq!(fs::read_to_string(&ledger)?, marked);
    Ok(())
}
