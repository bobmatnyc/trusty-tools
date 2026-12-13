//! #12294: a ledger close reaches the dashboard at once (Architect `b9538e34a3`,
//! `9025095acf`, `b6f466e86f`, `9f42dfee19`).
//!
//! Why: an Architect task closed in the ledger stayed open on the dashboard
//! until the next `il_dashboard_sync` run, and a failed sync was silent. The
//! hook path (`ilio.apply_block`) must also never hang on a stuck
//! `dashboard-db`: it tries the sync lock once, bounds each call at
//! `CLOSE_CALL_TIMEOUT_S` (5 s) and all closes together at `CLOSE_DEADLINE_S`
//! (10 s). The `datg` commands take the 300 s ilsync child bound. A dashboard failure is a
//! `warning:` line; the ledger close stands.
//! What: each test copies `tests/fixtures/il/base_datg` as an `ar` ledger (its `fx`
//! ids renamed at run time; the source names them `fx-T..`, see [`to_ar`], so no
//! Architect-shaped id literal is committed, `scripts/public_leak_patterns.txt` ARCH_ID),
//! points `DASHBOARD_ROOT` at a temp store and `DASHBOARD_DB_CMD` at a
//! scripted stub that logs its argv (`STUB_HANG`, `STUB_SLOW`, `STUB_FAIL`
//! steer it), then runs the `trusty-architect-il` binary: `ilio apply` (the
//! hook path) or `datg close` (the command path).
//! Test: `ilio_apply_close_marks_the_linked_dashboard_task_done`,
//! `ledger_close_calls_dashboard_db_with_bounded_timeout`,
//! `ilio_apply_close_keeps_the_ledger_close_when_the_dashboard_update_fails`,
//! `ilio_apply_close_tries_the_sync_lock_once`,
//! `datg_close_reaches_the_dashboard_past_the_hook_bound`.

mod exec_stub;

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

type R = Result<(), Box<dyn std::error::Error>>;

/// The frozen clock (`TRUSTY_IL_NOW`).
const NOW: i64 = 1_795_900_000;

/// The scripted `dashboard-db`: logs `$*`, answers `list items` from `$STUB_ITEMS`.
const STUB: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> "$STUB_LOG"
if [ "$1" = list ]; then
  if [ -n "$STUB_HANG" ]; then exec sleep 30; fi
  cat "$STUB_ITEMS"
  exit 0
fi
if [ -n "$STUB_SLOW" ]; then sleep "$STUB_SLOW"; fi
if [ -n "$STUB_FAIL" ]; then printf 'warning: schema note\nstore busy\n' >&2; exit 1; fi
exit 0
"#;

/// I-1 is the open task item linked to fx-T04; I-2 links fx-T05 but is done ([`to_ar`] on write).
const ITEMS: &str = r#"[{"id":"I-1","version":3,"data":{"kind":"task","status":"open","il":"fx-T04"}},{"id":"I-2","version":1,"data":{"kind":"task","status":"done","il":"fx-T05"}}]"#;

/// An IL block that closes three Architect tasks.
const BLOCK: &str = "```il\ntask: fx-T02\ndone: closed three tasks\npct: 10\nclose: fx-T04 fx-T05 fx-T06\nnext: go on\nevidence: verified by hand\n```\n";

struct Rig {
    tmp: tempfile::TempDir,
    project: PathBuf,
    dash: PathBuf,
    stub: PathBuf,
    log: PathBuf,
    items: PathBuf,
}

struct Ran {
    code: i32,
    stdout: String,
    stderr: String,
    took: Duration,
}

/// `base_datg` renamed to an `ar` (Architect) ledger, a dashboard root and the stub.
fn rig() -> Result<Rig, Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let project = tmp.path().join("p");
    let datg = project.join(".trusty-mpm/datg");
    fs::create_dir_all(&datg)?;
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/il/base_datg");
    for e in fs::read_dir(&src)? {
        let e = e?;
        if !e.path().is_file() {
            continue;
        }
        let text = fs::read_to_string(e.path())?
            .replace("fx-", "ar-")
            .replace("\"code\":\"fx\"", "\"code\":\"ar\"");
        fs::write(datg.join(e.file_name()), text)?;
    }
    let dash = tmp.path().join("dash");
    fs::create_dir_all(&dash)?;
    let stub = tmp.path().join("dashboard-db");
    exec_stub::write_executable(&stub, STUB)?;
    let items = tmp.path().join("items.json");
    fs::write(&items, to_ar(ITEMS))?;
    let log = tmp.path().join("stub.log");
    Ok(Rig {
        tmp,
        project,
        dash,
        stub,
        log,
        items,
    })
}

/// The run-time Architect id of a source `fx-T..` id: only `ar-T` closes reach the dashboard.
fn to_ar(s: &str) -> String {
    s.replace("fx-T", "ar-T")
}

/// The source form of an output's Architect ids: the inverse of [`to_ar`].
fn from_ar(s: &str) -> String {
    s.replace("ar-T", "fx-T")
}

/// Runs `trusty-architect-il <args>` against the rig with `extra` set; times it.
fn run(
    r: &Rig,
    args: &[&str],
    stdin: &str,
    extra: &[(&str, &str)],
) -> Result<Ran, Box<dyn std::error::Error>> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_trusty-architect-il"));
    cmd.args(args.iter().map(|a| to_ar(a)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for k in [
        "DATG_SESSION",
        "DATG_STATE_DIR",
        "TMUX_PANE",
        "ILIO_DIR",
        "STUB_HANG",
        "STUB_SLOW",
        "STUB_FAIL",
    ] {
        cmd.env_remove(k);
    }
    cmd.env("ILIO_PROJECT", &r.project)
        .env("ILIO_WHO", "tm-architect")
        .env("DASHBOARD_ROOT", &r.dash)
        .env("DASHBOARD_DB_CMD", &r.stub)
        .env("STUB_LOG", &r.log)
        .env("STUB_ITEMS", &r.items)
        .env("TMPDIR", r.tmp.path())
        .env("TRUSTY_IL_NOW", NOW.to_string());
    for (k, v) in extra {
        cmd.env(k, v);
    }
    let start = Instant::now();
    let mut child = cmd.spawn()?;
    child
        .stdin
        .take()
        .ok_or("stdin")?
        .write_all(to_ar(stdin).as_bytes())?;
    let out = child.wait_with_output()?;
    Ok(Ran {
        code: out.status.code().unwrap_or(-1),
        stdout: from_ar(&String::from_utf8_lossy(&out.stdout)),
        stderr: from_ar(&String::from_utf8_lossy(&out.stderr)),
        took: start.elapsed(),
    })
}

/// The stub's logged argv lines.
fn stub_log(r: &Rig) -> String {
    fs::read_to_string(&r.log).unwrap_or_default()
}

/// True when the ledger no longer holds `id` as a task and the archive does.
fn closed_in_ledger(r: &Rig, id: &str) -> Result<bool, Box<dyn std::error::Error>> {
    let id = to_ar(id);
    let dir = r.project.join(".trusty-mpm/datg");
    let st: serde_json::Value = serde_json::from_str(&fs::read_to_string(dir.join("state.json"))?)?;
    let live = st["tasks"]
        .as_array()
        .ok_or("tasks")?
        .iter()
        .any(|t| t["id"] == id);
    let archive = fs::read_to_string(dir.join("archive.jsonl"))?;
    Ok(!live && archive.contains(&format!("\"id\":\"{id}\"")))
}

/// #12294: an IL-block close marks the open dashboard task linked to it done
/// (`ilio.apply_block` -> `datg.close_on_dashboard` -> `il_dashboard_sync.close_task`).
#[test]
fn ilio_apply_close_marks_the_linked_dashboard_task_done() -> R {
    let r = rig()?;
    let out = run(&r, &["ilio", "apply"], BLOCK, &[])?;
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    assert!(out.stdout.starts_with("wrote "), "{}", out.stdout);
    let log = stub_log(&r);
    // One `list items` per closed task, one update for the one open linked item.
    assert_eq!(
        log.lines().filter(|l| *l == "list items").count(),
        3,
        "{log}"
    );
    let upd: Vec<&str> = log
        .lines()
        .filter(|l| l.starts_with("--actor il-sync update items"))
        .collect();
    assert_eq!(upd.len(), 1, "{log}");
    assert!(
        upd[0].starts_with("--actor il-sync update items I-1 --if-version 3 --json {\"status\": \"done\", \"done_at\": "),
        "{log}"
    );
    assert!(
        upd[0]
            .ends_with("\"status_note\": \"verified by hand\", \"outcome\": \"verified by hand\"}"),
        "{log}"
    );
    for want in [
        "datg: dashboard: I-1 done (fx-T04)\n",
        "datg: dashboard: no open dashboard task links fx-T05 (il/task); dashboard unchanged\n",
        "datg: dashboard: no open dashboard task links fx-T06 (il/task); dashboard unchanged\n",
    ] {
        assert!(
            out.stderr.contains(want),
            "{want:?} not in:\n{}",
            out.stderr
        );
    }
    for id in ["fx-T04", "fx-T05", "fx-T06"] {
        assert!(closed_in_ledger(&r, id)?, "{id} closed in the ledger");
    }
    Ok(())
}

/// #12294: on the hook path a hung `dashboard-db` is cut at 5 s per call and
/// 10 s for all closes together (`CLOSE_CALL_TIMEOUT_S`, `CLOSE_DEADLINE_S`);
/// each cut is a `warning:` line and the ledger close stands.
#[test]
fn ledger_close_calls_dashboard_db_with_bounded_timeout() -> R {
    // One close, the list hangs: cut at the 5 s call bound, not the 10 s deadline.
    let r = rig()?;
    let one = BLOCK.replace("close: fx-T04 fx-T05 fx-T06", "close: fx-T04");
    let out = run(&r, &["ilio", "apply"], &one, &[("STUB_HANG", "1")])?;
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    assert!(
        out.took >= Duration::from_millis(4500) && out.took < Duration::from_secs(9),
        "one hung call took {:?}",
        out.took
    );
    assert!(
        out.stderr.contains(
            "datg: warning: dashboard: fx-T04 not closed on the dashboard (TimeoutExpired: "
        ),
        "{}",
        out.stderr
    );
    assert!(
        out.stderr.contains("; il_dashboard_sync retries it\n"),
        "{}",
        out.stderr
    );
    assert!(closed_in_ledger(&r, "fx-T04")?);
    // Three closes, every list hangs: the 10 s deadline bounds them, not 3 x 5 s.
    let r = rig()?;
    let out = run(&r, &["ilio", "apply"], BLOCK, &[("STUB_HANG", "1")])?;
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    assert!(
        out.took >= Duration::from_secs(9) && out.took < Duration::from_secs(13),
        "three hung closes took {:?}",
        out.took
    );
    let warned: Vec<&str> = out
        .stderr
        .lines()
        .filter(|l| l.starts_with("datg: warning: dashboard: fx-T0"))
        .collect();
    assert_eq!(warned.len(), 3, "{}", out.stderr);
    assert!(
        warned.iter().all(|l| l.contains("(TimeoutExpired: ")
            || l.contains("(TimeoutError: dashboard close deadline passed)")),
        "{}",
        out.stderr
    );
    for id in ["fx-T04", "fx-T05", "fx-T06"] {
        assert!(closed_in_ledger(&r, id)?, "{id} closed in the ledger");
    }
    Ok(())
}

/// #12294 (Fail-Open): a failed dashboard update is a `warning:` line naming the
/// task, the item and the last real stderr line; the ledger close stands, exit 0.
#[test]
fn ilio_apply_close_keeps_the_ledger_close_when_the_dashboard_update_fails() -> R {
    let r = rig()?;
    let one = BLOCK.replace("close: fx-T04 fx-T05 fx-T06", "close: fx-T04");
    let out = run(&r, &["ilio", "apply"], &one, &[("STUB_FAIL", "1")])?;
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    assert!(out.stdout.starts_with("wrote "), "{}", out.stdout);
    assert!(
        out.stderr.contains(
            "datg: warning: dashboard: fx-T04 not closed on I-1 (store busy); il_dashboard_sync retries it\n"
        ),
        "{}",
        out.stderr
    );
    assert!(stub_log(&r).contains("--actor il-sync update items I-1 "));
    assert!(closed_in_ledger(&r, "fx-T04")?);
    Ok(())
}

/// #12294: the hook path tries the sync lock once (`wait_s=0`); a held lock is a
/// warning, `dashboard-db` is never called, and the ledger close stands.
#[test]
fn ilio_apply_close_tries_the_sync_lock_once() -> R {
    let r = rig()?;
    let tmpdir = r.tmp.path().to_string_lossy().into_owned();
    let env = |k: &str| (k == "TMPDIR").then(|| tmpdir.clone());
    let root = r.dash.to_string_lossy().into_owned();
    let held = trusty_architect::ilsync::acquire(&root, Duration::ZERO, &env)
        .map_err(|e| format!("{}: {}", e.class, e.text))?
        .ok_or("the test could not take the sync lock")?;
    let one = BLOCK.replace("close: fx-T04 fx-T05 fx-T06", "close: fx-T04");
    let out = run(&r, &["ilio", "apply"], &one, &[])?;
    drop(held);
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    assert!(out.took < Duration::from_secs(3), "took {:?}", out.took);
    assert!(
        out.stderr.contains(
            "datg: warning: dashboard: fx-T04 not closed on the dashboard (il_dashboard_sync held the lock 0s); il_dashboard_sync retries it\n"
        ),
        "{}",
        out.stderr
    );
    assert_eq!(stub_log(&r), "", "no dashboard-db call under a held lock");
    assert!(closed_in_ledger(&r, "fx-T04")?);
    Ok(())
}

/// #12294: `datg close` reaches the dashboard too, under the 300 s ilsync child
/// bound: a 6 s update completes there, while the hook path cuts the same call at 5 s.
#[test]
fn datg_close_reaches_the_dashboard_past_the_hook_bound() -> R {
    let r = rig()?;
    let project = r.project.to_string_lossy().into_owned();
    let out = run(
        &r,
        &[
            "datg",
            "--project",
            &project,
            "close",
            "fx-T04",
            "--outcome",
            "shipped",
        ],
        "",
        &[("STUB_SLOW", "6")],
    )?;
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    assert!(out.took >= Duration::from_secs(6), "took {:?}", out.took);
    assert!(
        out.stderr.contains("datg: dashboard: I-1 done (fx-T04)\n"),
        "{}",
        out.stderr
    );
    assert!(
        stub_log(&r).contains("\"status_note\": \"shipped\", \"outcome\": \"shipped\"}"),
        "{}",
        stub_log(&r)
    );
    let r = rig()?;
    let one = BLOCK.replace("close: fx-T04 fx-T05 fx-T06", "close: fx-T04");
    let out = run(&r, &["ilio", "apply"], &one, &[("STUB_SLOW", "6")])?;
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    assert!(
        out.stderr
            .contains("datg: warning: dashboard: fx-T04 not closed on I-1 (TimeoutExpired: "),
        "{}",
        out.stderr
    );
    Ok(())
}
